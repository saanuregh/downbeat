//! A task's `dates` rule and its time functions, which every start obeys: a run for a date the rule
//! is false for is skipped (whether or not its function reads the date, and by the input when the
//! rule takes it), a run before its `not_before` waits, one past its `start_by` expires, a time
//! function returning `None` sets no bound, the default date is the latest ready one, and
//! `ignore_conditions` runs it anyway, with every later run of its chain past its own `dates` rule
//! (decisions 152 to 154).

use crate::support;

use downbeat::rpc::types::Started;
use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::Text;
use downbeat_e2e::dated_tasks::Window;
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use support::rpc::{local_rpc, local_rpc_in};
use support::{Database, SOON, date, eventually, finished, until_run, utc_today};
use uuid::Uuid;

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
    assert_eq!(reason, "Skipped: 2030-01-08 is not one of odd_days.");

    let preview = rpc.retry_preview(even).await.unwrap();
    let expected = "2030-01-08 is not one of odd_days; the run would be skipped.";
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

    let run =
        rpc.start("today_off_accepts_panics", &market("nse")).for_date(utc_today()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
}

#[tokio::test]
async fn a_task_whose_function_takes_no_date_obeys_its_dates_for_the_date_its_run_is_for() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("undated_today_off", &()).for_date(utc_today()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
    assert_eq!(reason, format!("Skipped: {} is not one of today_off.", utc_today()));

    let preview = rpc.start("undated_today_off", &()).for_date(utc_today()).preview().await.unwrap();
    let expected = format!("{} is not one of today_off; the run would be skipped.", utc_today());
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
    let yesterday = utc_today().yesterday().unwrap();
    let expected = format!("{} is not one of today_off; the run is for {yesterday}, its latest.", utc_today());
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

    let root = rpc.start("closes_the_market", &market("nse")).for_date(utc_today()).send().await.unwrap();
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
    assert_eq!(reason, "Skipped: 2030-01-08 is not one of market_open.");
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
               FROM downbeat.run WHERE finished_at IS NULL AND run_id = '{waiting}'"
        ),
        SOON,
    )
    .await;
    let view = rpc.run(waiting).await;
    assert_eq!(view.for_date, utc_today(), "no date is ready, so the default date stands: today");
    let reason = view.reason;
    assert!(reason.starts_with("Waiting until "), "{reason}");
    assert!(
        reason.ends_with(&format!(", the earliest {}'s run may start (ready_in_a_century).", utc_today())),
        "{reason}"
    );

    let preview = rpc.start("never_ready", &()).preview().await.unwrap();
    assert!(
        preview.effects.iter().any(|effect| effect
            .starts_with(&format!("{}'s run may not start yet; it would wait until ", utc_today()))
            && effect.ends_with(" (ready_in_a_century).")),
        "{:?}",
        preview.effects
    );

    let forced = rpc.start("never_ready", &()).ignore_conditions().send().await.unwrap();
    assert!(matches!(forced, Started::New(_)), "ignoring conditions makes the start deliberate: {forced:?}");
    let (status, _, reason) = ended(&database, forced.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
}

/// Waits until the run waits for its `not_before`, with nothing counted and no call made.
async fn waits_for_its_not_before(database: &Database, run: Uuid) {
    until_run(
        &database.pool,
        run,
        "queued_because = 'scheduled_later' AND calls = 0 AND failures = 0 AND reason LIKE 'Waiting until %'",
    )
    .await;
}

#[tokio::test]
async fn a_run_waits_until_its_not_before_and_expires_once_its_start_by_has_passed() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let now = Timestamp::now();
    let seconds = SignedDuration::from_secs;
    let window = Window { not_before: Some(now + seconds(5)), start_by: Some(now + seconds(120)) };
    let runs = rpc.start("waits_then_expires", &window).send().await.unwrap().run_id();
    let too_late = Window { start_by: Some(now + seconds(3)), ..window.clone() };
    let expires = rpc.start("waits_then_expires", &too_late).send().await.unwrap().run_id();
    // The run that expires may already have ended by now, so only the one that runs is watched waiting.
    waits_for_its_not_before(&database, runs).await;
    let reason = rpc.run(runs).await.reason;
    assert!(reason.ends_with(&format!(", the earliest {}'s run may start (window_opens).", utc_today())), "{reason}");

    let done = finished(&database.pool, runs, SOON).await;
    assert_eq!(done.status, "succeeded", "it ran once its not_before had come: {}", done.reason);
    assert_eq!((done.calls, done.failures), (1, 0), "the wait counted nothing: {}", done.reason);
    let not_before = window.not_before.unwrap();
    let started: jiff_sqlx::Timestamp =
        sqlx::query_scalar("SELECT started_at FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(runs)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let started = started.to_jiff();
    assert!(started >= not_before, "it started at {started}, before its not_before {not_before}");

    let done = finished(&database.pool, expires, SOON).await;
    assert_eq!((done.status.as_str(), done.calls), ("expired", 0), "{}", done.reason);
    let prefix = format!("Expired: its latest start for {} was ", utc_today());
    assert!(done.reason.starts_with(&prefix) && done.reason.ends_with(" (window_closes)."), "{}", done.reason);
}

#[tokio::test]
async fn a_time_function_that_returns_none_sets_no_bound() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let past = Timestamp::now() - SignedDuration::from_secs(60);

    let unbounded = Window { not_before: None, start_by: None };
    let runs = rpc.start("waits_then_expires", &unbounded).send().await.unwrap().run_id();
    let done = finished(&database.pool, runs, SOON).await;
    assert_eq!(done.status, "succeeded", "neither function set a bound: {}", done.reason);

    let closed = Window { not_before: None, start_by: Some(past) };
    let expires = rpc.start("waits_then_expires", &closed).send().await.unwrap().run_id();
    let done = finished(&database.pool, expires, SOON).await;
    assert_eq!(done.status, "expired", "the same functions with a bound do bind: {}", done.reason);
}

#[tokio::test]
async fn a_start_without_a_date_is_for_the_latest_date_that_is_ready() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("ready_when_ended", &()).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!(utc_today().yesterday().unwrap())), "today has not ended, so yesterday");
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
    let expected = "2030-01-08 is not one of odd_days; the run would be skipped.";
    assert!(skipped.effects.iter().any(|effect| effect == expected), "{:?}", skipped.effects);

    let forced = rpc.start("odd_root", &()).for_date(even).ignore_conditions().preview().await.unwrap();
    let expected = "2030-01-08 is not one of odd_days; it would run anyway, as conditions are ignored.";
    assert!(forced.effects.iter().any(|effect| effect == expected), "{:?}", forced.effects);

    let odd = rpc.start("odd_root", &()).for_date(date("2030-01-07")).preview().await.unwrap();
    assert!(!odd.effects.iter().any(|effect| effect.contains("not one of")), "{:?}", odd.effects);

    let closed = rpc.start("market_dated", &market("closed")).for_date(even).preview().await.unwrap();
    let expected = "2030-01-08 is not one of market_open; the run would be skipped.";
    assert!(closed.effects.iter().any(|effect| effect == expected), "{:?}", closed.effects);
}

#[tokio::test]
async fn a_schedule_run_now_for_a_date_the_task_does_not_have_is_skipped() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    // `yesterday_at_most` has no date of today.
    let run = rpc.start_schedule("yesterday_at_most").for_date(utc_today()).send().await.unwrap().run_id();
    let (status, because, reason) = ended(&database, run).await;
    assert_eq!((status.as_str(), because.as_deref()), ("skipped", Some("date_off")), "{reason}");
}
