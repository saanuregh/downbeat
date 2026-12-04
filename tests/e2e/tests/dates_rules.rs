//! A job's own rules about dates, which every start obeys: a run for a date its `.dates` rule
//! turns off is skipped (undated jobs too, and by the input when the rule takes it), a run for a
//! date its `.not_before` rule says is not ready waits, the default date is the latest ready one,
//! and `ignore_conditions` runs it anyway (decisions 152 to 154).

use crate::support;

use chrono::{NaiveDate, Utc};
use downbeat_client::types::Started;
use downbeat_e2e::Text;
use serde_json::json;
use support::{Database, SOON, eventually, finished, with_api, with_api_in};
use uuid::Uuid;

fn date(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

/// Today in the test product's zone, UTC.
fn today() -> NaiveDate {
    Utc::now().date_naive()
}

fn market(name: &str) -> Text {
    Text { text: name.into() }
}

/// How a finished run ended: its status, why it was skipped, and its reason.
async fn ended(database: &Database, run: Uuid) -> (String, Option<String>, String) {
    let done = finished(&database.pool, run, SOON).await;
    (done.status, done.skipped_because, done.reason)
}

#[tokio::test]
async fn a_start_for_a_date_the_job_does_not_have_is_skipped_unless_conditions_are_ignored() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;

    let even = client.start("odd_root", &()).for_date(date("2030-01-08")).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, even).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
    assert_eq!(reason, "Skipped: 2030-01-08 is not one of this job's dates (even days are off).");

    let preview = client.retry(even).preview().await.unwrap();
    let expected = "2030-01-08 is not one of odd_root's dates; the run would be skipped (even days are off).";
    assert!(preview.effects.iter().any(|effect| effect == expected), "{:?}", preview.effects);
    let retried = client.retry(even).send().await.unwrap();
    let (status, because, _) = ended(&database, retried).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "a retry obeys it too");

    let forced =
        client.start("odd_root", &()).for_date(date("2030-01-08")).ignore_conditions().send().await.unwrap().run_id();
    let (status, _, reason) = ended(&database, forced).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn an_undated_job_s_dates_hold_for_the_date_its_run_was_due() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;

    let run = client.start("undated_today_off", &()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
    assert_eq!(reason, format!("Skipped: {} is not one of this job's dates (today is off).", today()));

    let preview = client.start("undated_today_off", &()).preview().await.unwrap();
    let expected =
        format!("{} is not one of undated_today_off's dates; the run would be skipped (today is off).", today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);

    // A run due yesterday, as a schedule catching up after midnight creates it, is for yesterday.
    database.hold("undated_today_off").await;
    let late = client.start("undated_today_off", &()).send().await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET due_at = now() - interval '1 day' WHERE run_id = $1")
        .bind(late)
        .execute(&database.pool)
        .await
        .unwrap();
    database.release().await;
    let (status, _, reason) = ended(&database, late).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn a_schedule_run_now_preview_leaves_a_date_the_job_does_not_have_to_the_job() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;

    let preview = client.start_schedule("undated_today_off").preview().await.unwrap();
    let expected =
        format!("{} is not one of undated_today_off's dates; the run would be skipped (today is off).", today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
    assert!(
        !preview.effects.iter().any(|effect| effect.starts_with("Today is off for this schedule")),
        "the schedule says nothing that contradicts it: {:?}",
        preview.effects
    );
}

#[tokio::test]
async fn a_chain_started_with_ignore_conditions_runs_followers_that_share_its_dates() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;

    let root = client.start("odd_root", &()).for_date(date("2030-01-08")).ignore_conditions().send().await.unwrap();
    let last = support::finished_job(&database.pool, "odd_last", SOON).await;
    assert_eq!(last.status, "succeeded", "{}", last.reason);
    assert_eq!(last.output, Some(json!("2030-01-08")));
    assert_eq!(finished(&database.pool, root.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_rule_that_takes_the_input_skips_one_input_and_runs_another_on_the_same_date() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let day = date("2030-01-08");

    let closed = client.start("market_dated", &market("closed")).for_date(day).send().await.unwrap().run_id();
    let open = client.start("market_dated", &market("open")).for_date(day).send().await.unwrap().run_id();

    let (status, because, reason) = ended(&database, closed).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
    assert_eq!(reason, "Skipped: 2030-01-08 is not one of this job's dates (the market is closed).");
    let done = finished(&database.pool, open, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!({ "text": "open on 2030-01-08" })));
}

#[tokio::test]
async fn a_run_for_a_date_not_ready_waits_without_spending_an_attempt_unless_conditions_are_ignored() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;

    let waiting = client.start("never_ready", &()).send().await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT queued_because = 'scheduled_later' AND failures = 0 AND calls = 0 AND run_at > now() + interval '1 year'
               FROM downbeat.run WHERE run_id = '{waiting}'"
        ),
        SOON,
    )
    .await;
    let view = client.run(waiting).await.unwrap();
    assert_eq!(view.for_date, Some(today()), "no date is ready, so the default date stands: today");
    let reason = view.reason;
    assert!(reason.starts_with("Waiting until "), "{reason}");
    assert!(reason.ends_with(&format!(", when {} is ready (ready_in_a_century).", today())), "{reason}");

    let preview = client.start("never_ready", &()).preview().await.unwrap();
    assert!(
        preview
            .effects
            .iter()
            .any(|effect| effect.starts_with(&format!("{} is not ready yet; the run would wait until ", today()))
                && effect.ends_with(" (ready_in_a_century).")),
        "{:?}",
        preview.effects
    );

    let forced = client.start("never_ready", &()).ignore_conditions().send().await.unwrap();
    assert!(matches!(forced, Started::New(_)), "ignoring conditions makes the start deliberate: {forced:?}");
    let (status, _, reason) = ended(&database, forced.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn a_start_without_a_date_is_for_the_latest_date_that_is_ready() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;

    let run = client.start("ready_when_ended", &()).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!(today().pred_opt().unwrap())), "today has not ended, so yesterday");
}

#[tokio::test]
async fn done_on_same_date_is_met_on_a_date_the_needed_job_does_not_have() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;

    let even = client.start("needs_odd_root", &()).for_date(date("2030-01-08")).send().await.unwrap().run_id();
    let (status, _, reason) = ended(&database, even).await;
    assert_eq!(status, "succeeded", "odd_root has no 2030-01-08 to wait for: {reason}");

    let odd = client.start("needs_odd_root", &()).for_date(date("2030-01-07")).send().await.unwrap().run_id();
    let (status, because, _) = ended(&database, odd).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("need_not_met")), "an odd date still needs it");

    let preview = client.start("needs_odd_root", &()).for_date(date("2030-01-08")).ignore_conditions().preview();
    let preview = preview.await.unwrap();
    assert!(preview.false_conditions.is_empty(), "the need is met: {:?}", preview.false_conditions);
}

#[tokio::test]
async fn a_start_preview_says_a_date_off_would_be_skipped_or_run_when_conditions_are_ignored() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let even = date("2030-01-08");

    let skipped = client.start("odd_root", &()).for_date(even).preview().await.unwrap();
    let expected = "2030-01-08 is not one of odd_root's dates; the run would be skipped (even days are off).";
    assert!(skipped.effects.iter().any(|effect| effect == expected), "{:?}", skipped.effects);

    let forced = client.start("odd_root", &()).for_date(even).ignore_conditions().preview().await.unwrap();
    let expected = "2030-01-08 is not one of odd_root's dates; it would run anyway, as conditions are ignored.";
    assert!(forced.effects.iter().any(|effect| effect == expected), "{:?}", forced.effects);

    let closed = client.start("market_dated", &market("closed")).for_date(even).preview().await.unwrap();
    let expected = "2030-01-08 is not one of market_dated's dates; the run would be skipped (the market is closed).";
    assert!(closed.effects.iter().any(|effect| effect == expected), "{:?}", closed.effects);
}

#[tokio::test]
async fn a_schedule_run_now_for_a_date_the_job_does_not_have_is_skipped() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;

    // `yesterday_at_most` has no date of today.
    let run = client.start_schedule("yesterday_at_most").for_date(today()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
}
