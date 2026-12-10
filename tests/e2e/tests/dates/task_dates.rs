//! A task's `dates` rule, which every start obeys: a run for a date it turns off is skipped
//! (whether or not its function reads the date, and by the input when the rule takes it), a run
//! for a date whose `from` has
//! not come waits, one whose `until` has passed expires, the default date is the latest ready one,
//! and `ignore_conditions` runs it anyway, with every later run of its chain past its own
//! `dates` rule (decisions 152 to 154).

use crate::support;

use chrono::{DateTime, NaiveDate, Utc};
use downbeat::rpc::types::Started;
use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::Text;
use downbeat_e2e::dated_tasks::Window;
use serde_json::json;
use support::rpc::{local_rpc, local_rpc_in};
use support::{Database, SOON, eventually, finished};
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
async fn a_start_for_a_date_the_task_does_not_have_is_skipped_unless_conditions_are_ignored() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let even = rpc.start("odd_root", &()).for_date(date("2030-01-08")).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, even).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
    assert_eq!(reason, "Skipped: 2030-01-08 is not one of this task's dates (even days are off).");

    let preview = rpc.retry_preview(even).await.unwrap();
    let expected = "2030-01-08 is not one of odd_root's dates; the run would be skipped (even days are off).";
    assert!(preview.effects.iter().any(|effect| effect == expected), "{:?}", preview.effects);
    let retried = rpc.retry(even).await.unwrap();
    let (status, because, _) = ended(&database, retried).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "a retry obeys it too");

    let forced =
        rpc.start("odd_root", &()).for_date(date("2030-01-08")).ignore_conditions().send().await.unwrap().run_id();
    let (status, _, reason) = ended(&database, forced).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn a_date_off_skips_the_run_before_its_accepts_rule_is_asked() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("today_off_accepts_panics", &market("nse")).for_date(today()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
}

#[tokio::test]
async fn a_task_whose_function_takes_no_date_obeys_its_dates_for_the_date_its_run_is_for() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("undated_today_off", &()).for_date(today()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
    assert_eq!(reason, format!("Skipped: {} is not one of this task's dates (today is off).", today()));

    let preview = rpc.start("undated_today_off", &()).for_date(today()).preview().await.unwrap();
    let expected =
        format!("{} is not one of undated_today_off's dates; the run would be skipped (today is off).", today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);

    // Without a date, the run is for the latest date its rule allows, yesterday.
    let latest = rpc.start("undated_today_off", &()).send().await.unwrap().run_id();
    let (status, _, reason) = ended(&database, latest).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn a_schedule_run_now_preview_leaves_a_date_the_task_does_not_have_to_the_task() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let preview = rpc.start_schedule("undated_today_off").preview().await.unwrap();
    let yesterday = today().pred_opt().unwrap();
    let expected =
        format!("{} is not one of undated_today_off's dates; the run is for {yesterday}, its latest.", today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
    assert!(
        !preview.effects.iter().any(|effect| effect.starts_with("Today is off for this schedule")),
        "the schedule says nothing that contradicts it: {:?}",
        preview.effects
    );
}

#[tokio::test]
async fn a_chain_started_with_ignore_conditions_runs_every_follower_on_an_off_date_but_checks_its_other_conditions() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let root = rpc.start("odd_root", &()).for_date(date("2030-01-08")).ignore_conditions().send().await.unwrap();
    assert_eq!(finished(&database.pool, root.run_id(), SOON).await.status, "succeeded");
    let last = support::finished_task(&database.pool, "odd_last", SOON).await;
    assert_eq!(last.status, "succeeded", "{}", last.reason);
    assert_eq!(last.output, Some(json!("2030-01-08")));
    let own_rule = support::finished_task(&database.pool, "odd_by_its_own_rule", SOON).await;
    assert_eq!(own_rule.status, "succeeded", "a rule of its own is ignored too: {}", own_rule.reason);
    let needing = support::finished_task(&database.pool, "odd_needs_dated_target", SOON).await;
    assert_eq!(
        (needing.status.as_str(), needing.skipped_because.as_deref()),
        ("skipped", Some("need_not_met")),
        "only its date is ignored for a follower: {}",
        needing.reason
    );
}

#[tokio::test]
async fn a_follower_checks_the_dates_rule_it_shares_with_its_parent() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let root = rpc.start("closes_the_market", &market("nse")).for_date(today()).send().await.unwrap();
    let (status, _, reason) = ended(&database, root.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
    let follower = support::finished_task(&database.pool, "after_the_market_closes", SOON).await;
    assert_eq!(
        (follower.status.as_str(), follower.skipped_because.as_deref()),
        ("skipped", Some("date_off")),
        "the rule turns its own input's date off: {}",
        follower.reason
    );
}

#[tokio::test]
async fn a_rule_that_takes_the_input_skips_one_input_and_runs_another_on_the_same_date() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let day = date("2030-01-08");

    let closed = rpc.start("market_dated", &market("closed")).for_date(day).send().await.unwrap().run_id();
    let open = rpc.start("market_dated", &market("open")).for_date(day).send().await.unwrap().run_id();

    let (status, because, reason) = ended(&database, closed).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
    assert_eq!(reason, "Skipped: 2030-01-08 is not one of this task's dates (the market is closed).");
    let done = finished(&database.pool, open, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!({ "text": "open on 2030-01-08" })));
}

#[tokio::test]
async fn a_run_for_a_date_not_ready_waits_without_spending_an_attempt_unless_conditions_are_ignored() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let waiting = rpc.start("never_ready", &()).send().await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT queued_because = 'scheduled_later' AND failures = 0 AND calls = 0 AND run_at > now() + interval '1 year'
               FROM downbeat.run WHERE run_id = '{waiting}'"
        ),
        SOON,
    )
    .await;
    let view = rpc.run(waiting).await;
    assert_eq!(view.for_date, today(), "no date is ready, so the default date stands: today");
    let reason = view.reason;
    assert!(reason.starts_with("Waiting until "), "{reason}");
    assert!(reason.ends_with(&format!(", the earliest {}'s run may start (ready_in_a_century).", today())), "{reason}");

    let preview = rpc.start("never_ready", &()).preview().await.unwrap();
    assert!(
        preview
            .effects
            .iter()
            .any(|effect| effect.starts_with(&format!("{}'s run may not start yet; it would wait until ", today()))
                && effect.ends_with(" (ready_in_a_century).")),
        "{:?}",
        preview.effects
    );

    let forced = rpc.start("never_ready", &()).ignore_conditions().send().await.unwrap();
    assert!(matches!(forced, Started::New(_)), "ignoring conditions makes the start deliberate: {forced:?}");
    let (status, _, reason) = ended(&database, forced.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
}

/// Waits until the run waits for its date's `from`, with no call made.
async fn waits_for_its_from(database: &Database, run: Uuid) {
    let query = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND queued_because = 'scheduled_later'
           AND calls = 0 AND queued_reason LIKE 'Waiting until %')"
    );
    eventually(&database.pool, &query, SOON).await;
}

#[tokio::test]
async fn one_dates_rule_makes_a_run_wait_until_its_from_and_expire_once_its_until_has_passed() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let now = Utc::now();
    let seconds = chrono::TimeDelta::seconds;

    let window = Window { from: now + seconds(5), until: now + seconds(120) };
    let runs = rpc.start("waits_then_expires", &window).send().await.unwrap().run_id();
    let too_late = Window { from: now + seconds(5), until: now + seconds(3) };
    let expires = rpc.start("waits_then_expires", &too_late).send().await.unwrap().run_id();
    // The run that expires may already have ended by now, so only the one that runs is watched waiting.
    waits_for_its_from(&database, runs).await;

    let done = finished(&database.pool, runs, SOON).await;
    assert_eq!(done.status, "succeeded", "it ran once its from had come: {}", done.reason);
    let started: DateTime<Utc> = sqlx::query_scalar("SELECT started_at FROM downbeat.run_history WHERE run_id = $1")
        .bind(runs)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(started >= window.from, "it started at {started}, before its from {}", window.from);

    let done = finished(&database.pool, expires, SOON).await;
    assert_eq!((done.status.as_str(), done.calls), ("expired", 0), "{}", done.reason);
    let prefix = format!("Expired: its latest start for {} was ", today());
    assert!(done.reason.starts_with(&prefix) && done.reason.ends_with(" (in_the_window)."), "{}", done.reason);
}

#[tokio::test]
async fn a_start_without_a_date_is_for_the_latest_date_that_is_ready() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("ready_when_ended", &()).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!(today().pred_opt().unwrap())), "today has not ended, so yesterday");
}

#[tokio::test]
async fn done_on_same_date_is_met_on_a_date_the_needed_task_does_not_have() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let even = rpc.start("needs_odd_root", &()).for_date(date("2030-01-08")).send().await.unwrap().run_id();
    let (status, _, reason) = ended(&database, even).await;
    assert_eq!(status, "succeeded", "odd_root has no 2030-01-08 to wait for: {reason}");

    let odd = rpc.start("needs_odd_root", &()).for_date(date("2030-01-07")).send().await.unwrap().run_id();
    let (status, because, _) = ended(&database, odd).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("need_not_met")), "an odd date still needs it");

    let preview = rpc.start("needs_odd_root", &()).for_date(date("2030-01-08")).ignore_conditions().preview();
    let preview = preview.await.unwrap();
    assert!(preview.false_conditions.is_empty(), "the need is met: {:?}", preview.false_conditions);
}

#[tokio::test]
async fn a_start_preview_says_a_date_off_would_be_skipped_or_run_when_conditions_are_ignored() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let even = date("2030-01-08");

    let skipped = rpc.start("odd_root", &()).for_date(even).preview().await.unwrap();
    let expected = "2030-01-08 is not one of odd_root's dates; the run would be skipped (even days are off).";
    assert!(skipped.effects.iter().any(|effect| effect == expected), "{:?}", skipped.effects);

    let forced = rpc.start("odd_root", &()).for_date(even).ignore_conditions().preview().await.unwrap();
    let expected = "2030-01-08 is not one of odd_root's dates; it would run anyway, as conditions are ignored.";
    assert!(forced.effects.iter().any(|effect| effect == expected), "{:?}", forced.effects);

    let closed = rpc.start("market_dated", &market("closed")).for_date(even).preview().await.unwrap();
    let expected = "2030-01-08 is not one of market_dated's dates; the run would be skipped (the market is closed).";
    assert!(closed.effects.iter().any(|effect| effect == expected), "{:?}", closed.effects);
}

#[tokio::test]
async fn a_schedule_run_now_for_a_date_the_task_does_not_have_is_skipped() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    // `yesterday_at_most` has no date of today.
    let run = rpc.start_schedule("yesterday_at_most").for_date(today()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
}
