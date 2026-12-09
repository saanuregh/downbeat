//! Dated tasks: the date a run is for, from a schedule, a start, a link or `run.start`; which dates
//! a task has; and the rules that read the date (same work, `if_changed`, needs, the latest date
//! only, backfills).

use crate::support;

use chrono::{NaiveDate, Utc};
use downbeat::measure;
use downbeat::rpc::types::{BackfillRequest, Done, ErrorCode, Started};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::Text;
use downbeat_e2e::{ScheduleGroup, definition_for};
use serde_json::{Value, json};
use sqlx::PgPool;
use support::rpc::{input, local_rpc, refusal, start_call};
use support::{Database, SOON, e2e_app, eventually, finished, latest_odd_on_or_before};
use uuid::Uuid;

/// How the RPC refuses a malformed request.
const BAD_REQUEST: (Code, Option<ErrorCode>) = (Code::InvalidParams, Some(ErrorCode::BadRequest));

fn date(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

/// Today in the test product's zone, UTC.
fn today() -> NaiveDate {
    Utc::now().date_naive()
}

async fn for_date(pool: &PgPool, run_id: Uuid) -> Option<NaiveDate> {
    sqlx::query_scalar(
        "SELECT for_date FROM downbeat.run WHERE run_id = $1
         UNION ALL SELECT for_date FROM downbeat.run_history WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn text(value: &str) -> Text {
    Text { text: value.into() }
}

#[tokio::test]
async fn a_scheduled_run_is_for_its_occurrence_s_date_or_the_date_its_rule_chooses() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();
    let schedules = ["dated_today", "dated_previous"];
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(&schedules[..])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '11 minutes'
          WHERE schedule = ANY($1)",
    )
    .bind(&schedules[..])
    .execute(pool)
    .await
    .unwrap();
    measure::fire_due_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();

    let runs: Vec<(String, Option<NaiveDate>, bool)> = sqlx::query_as(
        "SELECT schedule, for_date, joins_queued_work FROM downbeat.run WHERE task_name = 'dated_clock' ORDER BY schedule",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    // Yesterday is not one of the task's dates, so the rule's valid date before today is the day
    // before that.
    let previous = today() - chrono::TimeDelta::days(2);
    assert_eq!(runs.len(), 2, "the same input on two dates is not joined: {runs:?}");
    assert_eq!((runs[0].0.as_str(), runs[0].1), ("dated_previous", Some(previous)), "{runs:?}");
    assert_eq!((runs[1].0.as_str(), runs[1].1), ("dated_today", Some(today())), "{runs:?}");
    assert!(runs[0].2 && runs[1].2, "both are covered by rule 1, each for its own date: {runs:?}");
}

#[tokio::test]
async fn a_start_without_a_date_is_for_the_default_date_and_joins_the_same_work_there() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    database.hold("dated_child").await;
    database.hold("dated_parent").await;
    let rpc = local_rpc(&database).await;

    let child = rpc.start_task("dated_child", text("a")).await;
    assert_eq!(for_date(pool, child.run_id()).await, Some(latest_odd_on_or_before(today())), "the latest valid date");

    let first = rpc.start_task("dated_parent", text("a")).await;
    let again = rpc.start_task("dated_parent", text("a")).await;
    assert_eq!(again, Started::Joined(first.run_id()), "the same work on the same date joins");
    assert_eq!(for_date(pool, first.run_id()).await, Some(today()), "every date is valid: today");

    let yesterday = today().pred_opt().unwrap();
    let earlier = rpc.start_task_with("dated_parent", input(text("a")).for_date(yesterday)).await;
    assert!(matches!(earlier, Started::New(_)), "{earlier:?}");
    assert_eq!(for_date(pool, earlier.run_id()).await, Some(yesterday));

    let undated = rpc.refused(start_call("echo", input(text("a")).for_date(yesterday))).await;
    assert_eq!(refusal(&undated), BAD_REQUEST, "an undated task refuses a date: {undated}");
}

#[tokio::test]
async fn a_linked_child_and_run_start_inherit_the_date_and_for_date_overrides_it() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let day = date("2030-01-03");

    let parent = rpc.start_task_with("dated_parent", input(text("a")).for_date(day)).await;
    let child = support::finished_task(pool, "dated_child", SOON).await;
    assert_eq!(child.status, "succeeded", "{}", child.reason);
    assert_eq!(child.output, Some(json!({ "text": "a on 2030-01-03 then 2030-01-03" })));
    assert_eq!(for_date(pool, child.run_id).await, Some(day));
    assert_eq!(finished(pool, parent.run_id(), SOON).await.status, "succeeded");
    let after_middle = support::finished_task(pool, "dated_after_middle", SOON).await;
    assert_eq!(for_date(pool, after_middle.run_id).await, Some(day), "an undated task between keeps the chain's date");

    rpc.start_task("undated_parent", ()).await;
    let after_undated = support::finished_task(pool, "dated_after_undated", SOON).await;
    assert_eq!(after_undated.output, Some(json!(today())), "an undated parent's child takes the default date");

    let starter = rpc.start_task_with("dated_starter", input(()).for_date(day)).await;
    let ended = finished(pool, starter.run_id(), SOON).await;
    assert_eq!(ended.status, "succeeded", "{}", ended.reason);
    let ids: Vec<Uuid> =
        ended.output.unwrap()["text"].as_str().unwrap().split(',').map(|id| id.parse().unwrap()).collect();
    assert_eq!(for_date(pool, ids[0]).await, Some(day), "run.start passes the caller's date");
    assert_eq!(for_date(pool, ids[1]).await, Some(date("2030-01-02")), ".for_date overrides it");
    assert_eq!(for_date(pool, ids[2]).await, None, "an undated task ignores it");
}

#[tokio::test]
async fn if_changed_compares_with_the_last_success_for_the_same_date() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let outcome_on = |day: &'static str| {
        let rpc = &rpc;
        async move {
            rpc.start_task_with("dated_parent", input(text("a")).for_date(date(day))).await;
            let sql = format!(
                "SELECT count(*) = 1 FROM downbeat.run_history WHERE task_name = 'dated_if_changed' AND for_date = '{day}'
                    AND finished_at > now() - interval '30 seconds'
                    AND NOT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'dated_if_changed')"
            );
            eventually(pool, &sql, SOON).await;
            let status: (String, Option<String>) = sqlx::query_as(
                "SELECT status, skipped_because FROM downbeat.run_history
                  WHERE task_name = 'dated_if_changed' ORDER BY finished_at DESC LIMIT 1",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            status
        }
    };
    assert_eq!(outcome_on("2030-01-03").await, ("succeeded".into(), None));
    assert_eq!(outcome_on("2030-01-04").await, ("succeeded".into(), None), "another date's success does not count");
    // The same input on the first date again.
    let started = rpc.start_task_with("dated_parent", input(text("a")).for_date(date("2030-01-03"))).await;
    finished(pool, started.run_id(), SOON).await;
    eventually(
        pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE task_name = 'dated_if_changed' AND status = 'skipped')",
        SOON,
    )
    .await;
    let skipped: (Option<NaiveDate>, Option<String>) = sqlx::query_as(
        "SELECT for_date, skipped_because FROM downbeat.run_history WHERE task_name = 'dated_if_changed' AND status = 'skipped'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(skipped, (Some(date("2030-01-03")), Some("input_unchanged".into())));
}

#[tokio::test]
async fn done_on_same_date_is_met_only_by_a_success_for_the_run_s_date() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let day = date("2030-01-03");
    let needs_on = |day: NaiveDate| {
        let rpc = &rpc;
        async move {
            let started = rpc.start_task_with("needs_same_date", input(()).for_date(day)).await;
            let done = finished(pool, started.run_id(), SOON).await;
            (done.status, done.skipped_because)
        }
    };
    assert_eq!(needs_on(day).await, ("skipped".into(), Some("need_not_met".into())));

    let parent = rpc.start_task_with("dated_parent", input(text("a")).for_date(day)).await;
    assert_eq!(finished(pool, parent.run_id(), SOON).await.status, "succeeded");
    assert_eq!(needs_on(day).await, ("succeeded".into(), None));
    assert_eq!(needs_on(day.succ_opt().unwrap()).await, ("skipped".into(), Some("need_not_met".into())));
}

#[tokio::test]
async fn a_latest_date_only_task_skips_a_date_older_than_one_that_ran_and_refuses_a_backfill() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let yesterday = today().pred_opt().unwrap();
    let before = yesterday.pred_opt().unwrap();

    // Nothing newer has run: yesterday's run is the latest, as a morning run for the last session.
    let first = rpc.start_task_with("latest_only", input(()).for_date(yesterday)).await;
    assert_eq!(finished(pool, first.run_id(), SOON).await.status, "succeeded");

    let latest = rpc.start_task("latest_only", ()).await;
    assert_eq!(finished(pool, latest.run_id(), SOON).await.status, "succeeded");

    // Today has run, so an older date would overwrite it.
    let older = rpc.start_task_with("latest_only", input(()).for_date(before)).await;
    let older = finished(pool, older.run_id(), SOON).await;
    assert_eq!((older.status.as_str(), older.skipped_because.as_deref()), ("skipped", Some("not_latest_date")));
    assert_eq!(
        older.reason,
        format!("Skipped: only the latest date runs; {before} is older than {}, which has run.", today()),
        "{older:?}"
    );

    let request = BackfillRequest::new("latest_only", yesterday, yesterday);
    let refused = rpc.refused(Request::BackfillsStart { request, preview: false }).await;
    assert_eq!(refusal(&refused), BAD_REQUEST, "{refused}");
}

#[tokio::test]
async fn a_run_queued_before_its_task_was_dated_fails_as_bad_input() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    database.hold("dated_target").await;
    let rpc = local_rpc(&database).await;

    // As a deploy that dates a task finds its queued runs: no date on the row.
    let queued = rpc.start_task("dated_target", ()).await.run_id();
    sqlx::query("UPDATE downbeat.run SET for_date = NULL WHERE run_id = $1").bind(queued).execute(pool).await.unwrap();
    database.release().await;

    let done = finished(pool, queued, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("bad_input")),
        "{}",
        done.reason
    );
    assert_eq!(
        done.reason,
        "Failed: the input does not fit the task: the task became dated after this run was queued, so the run has no \
         date."
    );
    assert_eq!(done.calls, 0, "its function was never called");
}

#[tokio::test]
async fn a_backfill_of_an_undated_task_is_refused() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let day = date("2030-01-03");
    let request = BackfillRequest::new("echo", day, day);
    let refused = rpc.refused(Request::BackfillsStart { request, preview: false }).await;
    assert_eq!(refusal(&refused), BAD_REQUEST, "{refused}");
    assert!(
        refused.to_string().starts_with("echo is not dated: give its function a `date: ForDate` parameter ("),
        "{refused}"
    );
}

#[tokio::test]
async fn a_backfill_of_a_linked_child_runs_each_valid_date_in_order_with_the_input_given() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let request =
        BackfillRequest::new("dated_child", date("2030-01-01"), date("2030-01-06")).input(json!({ "text": "x" }));
    let started: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;

    let runs: Vec<(Option<NaiveDate>, Value, Value)> = sqlx::query_as(
        "SELECT for_date, input, output FROM downbeat.run_history
          WHERE task_name = 'dated_child' AND started_by = 'backfill' ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let dates: Vec<Option<NaiveDate>> = runs.iter().map(|run| run.0).collect();
    assert_eq!(dates, ["2030-01-01", "2030-01-03", "2030-01-05"].map(|day| Some(date(day))), "even dates are off");
    assert!(runs.iter().all(|run| run.1 == json!({ "text": "x" })), "{runs:?}");
    assert_eq!(runs[1].2, json!({ "text": "x then 2030-01-03" }));
}

#[tokio::test]
async fn a_follower_without_dates_backfills_every_date_its_parent_s_rule_turns_off() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let request = BackfillRequest::new("every_date_follower", date("2030-01-01"), date("2030-01-04"));
    let started: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;

    let dates: Vec<Option<NaiveDate>> = sqlx::query_scalar(
        "SELECT for_date FROM downbeat.run_history
          WHERE task_name = 'every_date_follower' AND started_by = 'backfill' ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        dates,
        ["2030-01-01", "2030-01-02", "2030-01-03", "2030-01-04"].map(|day| Some(date(day))),
        "odd_root's rule is not its"
    );
}

#[test]
fn a_follower_without_dates_shows_every_date_and_takes_today_as_its_default_date() {
    let (ok, printed) = e2e_app(&["check"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("  every_date_follower\n    after odd_root\n    for every date\n"), "{printed}");

    let (ok, printed) = e2e_app(&["run-once", "every_date_follower"]);
    assert!(ok, "{printed}");
    assert!(printed.contains(&today().to_string()), "{printed}");
}

#[tokio::test]
async fn a_dated_program_task_gets_its_date_in_its_function_and_its_environment() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let started = rpc.start_task_with("dated_program", input(()).for_date(date("2030-01-03"))).await;
    let done = finished(pool, started.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "the program's TASK_DATE is its function's date: {:?}", done.stderr_tail);
}

#[test]
fn run_once_calls_a_dated_task_for_the_date_given_or_the_default_date() {
    let (ok, printed) =
        e2e_app(&["run-once", "dated_parent", "--input", r#"{"text":"a"}"#, "--for-date", "2030-01-03"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("a on 2030-01-03"), "{printed}");

    let (ok, printed) = e2e_app(&["run-once", "dated_child", "--input", r#"{"text":"a"}"#]);
    assert!(ok, "{printed}");
    assert!(printed.contains(&format!("a then {}", latest_odd_on_or_before(today()))), "{printed}");

    let (ok, printed) = e2e_app(&["run-once", "dated_starter"]);
    assert!(!ok, "run-once refuses run.start: {printed}");
    assert!(printed.contains("run-once cannot start other tasks"), "{printed}");
}

#[test]
fn run_once_refuses_a_date_for_an_undated_task() {
    let (ok, printed) = e2e_app(&["run-once", "echo", "--input", r#"{"text":"a"}"#, "--for-date", "2030-01-03"]);
    assert!(!ok, "{printed}");
    assert!(printed.contains("echo is not dated, so it takes no --for-date"), "{printed}");

    let (ok, printed) = e2e_app(&["run-once", "dated_parent", "--input", r#"{"text":"a"}"#, "--date", "2030-01-03"]);
    assert!(!ok && printed.contains("--date"), "the date is --for-date, as for start: {printed}");
}

// Spec 1.9f: run-once obeys the task's own rules, `dates` and then `accepts`, as a worker does
// before a run's first call, unless told to ignore conditions; it does not wait for a date's ready
// time.
#[test]
fn run_once_obeys_the_task_rules_unless_told_to_ignore_them() {
    let even = ["run-once", "dated_child", "--input", r#"{"text":"a"}"#, "--for-date", "2030-01-04"];
    let (ok, printed) = e2e_app(&even);
    assert!(ok, "a date off skips, as a skipped run does: {printed}");
    assert!(printed.contains("Skipped: 2030-01-04 is not one of this task's dates (even days are off)."), "{printed}");
    assert!(!printed.contains("a then 2030-01-04"), "the function was called: {printed}");
    let (ok, printed) = e2e_app(&[&even[..], &["--ignore-conditions"]].concat());
    assert!(ok && printed.contains("a then 2030-01-04"), "{printed}");

    let (ok, printed) = e2e_app(&["run-once", "never_ready", "--for-date", "2030-01-03"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("NotReady(\"Waiting until 2129-"), "it reports the ready time and stops: {printed}");

    let yesterday = (today() - chrono::Days::new(1)).to_string();
    let (ok, printed) = e2e_app(&["run-once", "starts_by_midnight", "--for-date", &yesterday]);
    assert!(!ok, "a date past its latest start fails: {printed}");
    assert!(printed.contains(&format!("Expired: its latest start for {yesterday} was")), "{printed}");

    let (ok, printed) = e2e_app(&["run-once", "guarded", "--input", r#"{"n":-1}"#]);
    assert!(ok, "{printed}");
    assert!(printed.contains("Skipped: positive does not accept this input."), "{printed}");
    let (ok, printed) = e2e_app(&["run-once", "guarded", "--input", r#"{"n":-1}"#, "--ignore-conditions"]);
    assert!(ok && printed.contains("Succeeded("), "{printed}");

    let (ok, printed) = e2e_app(&["run-once", "today_off_accepts_panics", "--input", r#"{"text":"a"}"#]);
    assert!(ok, "the date decides before the input is judged: {printed}");
    assert!(printed.contains("(today is off)"), "{printed}");
}
