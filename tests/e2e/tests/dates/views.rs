//! What the API shows of dated tasks: each run's date, a task's recent dates, the runs of one date,
//! and a backfill that names no schedule.

use crate::support;

use chrono::{Days, NaiveDate, Utc};
use downbeat::rpc::types::{
    BackfillRequest, BackfillView, DateState, Done, ErrorCode, Page, PageRequest, Preview, RunStatus, RunView,
    RunsQuery, TaskView,
};
use downbeat::rpc::{Code, Request};
use serde_json::json;
use support::rpc::{input, local_rpc_without_worker, refusal};
use support::{Database, latest_odd_on_or_before};
use uuid::Uuid;

fn before(day: NaiveDate, days: u64) -> NaiveDate {
    day.checked_sub_days(Days::new(days)).unwrap()
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x2000 + n)
}

/// `dated_child`'s runs, `n` days before its default date `d`:
/// - d: queued; d-2: running, after an older success;
/// - d-4: succeeded after a failure; d-6: failed after a success;
/// - d-8: only skipped, which counts as decided; d-1: off (even), though a run for it succeeded.
async fn seed(database: &Database, latest: NaiveDate) {
    let pool = &database.pool;
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
         VALUES ('00000000-0000-0000-0000-000000000d00', 'rules', 'dated_child')",
    )
    .execute(pool)
    .await
    .unwrap();
    for (n, state, days_before) in [(1, "queued", 0), (2, "running", 2)] {
        sqlx::query(
            "INSERT INTO downbeat.run (run_id, task_name, queue, status, run_at, due_at, started_by, chain_id,
                                       input, for_date, calls, lease_owner, lease_expires_at)
             VALUES ($1, 'dated_child', 'default', $2, '2999-01-01 00:00:00+00', now(), 'client',
                     '00000000-0000-0000-0000-000000000d00', '{\"text\": \"x\"}', $3,
                     CASE WHEN $2 = 'running' THEN 1 ELSE 0 END,
                     CASE WHEN $2 = 'running' THEN 'w1' END,
                     CASE WHEN $2 = 'running' THEN now() + interval '1 hour' END)",
        )
        .bind(id(n))
        .bind(state)
        .bind(before(latest, days_before))
        .execute(pool)
        .await
        .unwrap();
    }
    // (run, status, days before the default date, minutes ago it finished)
    for (n, status, days_before, minutes_ago) in [
        (10, "succeeded", 2, 60),
        (11, "failed", 4, 60),
        (12, "succeeded", 4, 30),
        (13, "succeeded", 6, 60),
        (14, "failed", 6, 30),
        (15, "skipped", 8, 30),
        (16, "succeeded", 1, 30),
    ] {
        sqlx::query(
            "INSERT INTO downbeat.run_history (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                                               created_at, status, reason, started_at, finished_at, dry_run, for_date)
             VALUES ($1, 'dated_child', 'default', 0, now(), 'client', '00000000-0000-0000-0000-000000000d00',
                     now() - interval '1 minute' * $3, $2, 'Seeded.', now() - interval '1 minute' * $3,
                     now() - interval '1 minute' * $3, false, $4)",
        )
        .bind(id(n))
        .bind(status)
        .bind(f64::from(minutes_ago))
        .bind(before(latest, days_before))
        .execute(pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_dated_task_s_view_shows_each_recent_date_s_latest_run_or_why_it_has_none() {
    let database = Database::fresh().await;
    let latest = latest_odd_on_or_before(Utc::now().date_naive());
    seed(&database, latest).await;
    // A dry run did none of the date's work, so its success leaves the date missing.
    sqlx::query(
        "INSERT INTO downbeat.run_history (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                                           created_at, status, reason, started_at, finished_at, dry_run, for_date)
         VALUES ($1, 'dated_child', 'default', 0, now(), 'client', '00000000-0000-0000-0000-000000000d00',
                 now(), 'succeeded', 'Seeded.', now(), now(), true, $2)",
    )
    .bind(id(17))
    .bind(before(latest, 10))
    .execute(&database.pool)
    .await
    .unwrap();
    let rpc = local_rpc_without_worker(&database).await;

    let task = rpc.task("dated_child").await;
    assert!(task.reads_date && !task.latest_date_only, "{task:?}");
    assert_eq!(task.dates.as_deref(), Some("odd_days"));
    assert_eq!(task.recent_dates.len(), 30);
    assert_eq!(task.recent_dates.first().unwrap().date, before(latest, 29));
    let on = |days_before| {
        let status = task.recent_dates.iter().find(|status| status.date == before(latest, days_before)).unwrap();
        (status.state, status.run_id)
    };
    assert_eq!(on(0), (DateState::Queued, Some(id(1))));
    assert_eq!(on(1), (DateState::Off, None), "an off date stays off, whatever ran for it");
    assert_eq!(on(2), (DateState::Running, Some(id(2))), "an unfinished run comes before history");
    assert_eq!(on(4), (DateState::Succeeded, Some(id(12))));
    assert_eq!(on(6), (DateState::Failed, Some(id(14))));
    assert_eq!(on(8), (DateState::Skipped, Some(id(15))), "a skipped run decided the date");
    assert_eq!(on(10), (DateState::Missing, None), "a dry run's success is not the date's work");
    assert_eq!(on(3), (DateState::Off, None));

    let listed: Vec<TaskView> = rpc.call(Request::TasksList {}).await;
    let listed = listed.iter().find(|task| task.name == "dated_child").unwrap();
    assert!(listed.reads_date && listed.recent_dates.is_empty(), "only the single-task view reads dates");
}

#[tokio::test]
async fn a_task_whose_function_takes_no_date_shows_its_dates_too() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let task = rpc.task("echo").await;
    assert_eq!((task.reads_date, task.latest_date_only, task.dates), (false, false, None));
    let today = Utc::now().date_naive();
    assert_eq!(task.recent_dates.len(), 30, "every date is one of its dates");
    assert_eq!(task.recent_dates.last().map(|day| (day.date, day.state)), Some((today, DateState::Missing)));
}

#[tokio::test]
async fn the_runs_of_one_date_need_the_task_and_carry_their_date() {
    let database = Database::fresh().await;
    let latest = latest_odd_on_or_before(Utc::now().date_naive());
    seed(&database, latest).await;
    let rpc = local_rpc_without_worker(&database).await;

    let page: Page<RunView> =
        rpc.call(Request::RunsList(RunsQuery::new().task("dated_child").for_date(before(latest, 4)))).await;
    let runs: Vec<(Uuid, NaiveDate)> = page.items.iter().map(|run| (run.run_id, run.for_date)).collect();
    assert_eq!(runs, [(id(12), before(latest, 4)), (id(11), before(latest, 4))]);

    let page: Page<RunView> = rpc.call(Request::RunsList(RunsQuery::new().task("dated_child").for_date(latest))).await;
    let queued: Vec<(Uuid, RunStatus, NaiveDate)> =
        page.items.iter().map(|run| (run.run_id, run.status, run.for_date)).collect();
    assert_eq!(queued, [(id(1), RunStatus::Queued, latest)]);
    assert_eq!(rpc.run(id(1)).await.for_date, latest);
    assert_eq!(rpc.run(id(14)).await.for_date, before(latest, 6));

    let refused = rpc.refused(Request::RunsList(RunsQuery::new().for_date(latest))).await;
    assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{refused}");
    assert!(refused.to_string().starts_with("filter by for_date only together with task ("), "{refused}");
}

#[tokio::test]
async fn a_backfill_without_a_schedule_shows_none_and_its_input() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let day = downbeat::date!("2030-01-01");
    let request = BackfillRequest::new("dated_child", day, day).input(json!({ "text": "x" }));
    let started: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    let id = started.id.expect("a backfill's id");

    let page: Page<BackfillView> =
        rpc.call(Request::BackfillsList { task: Some("dated_child".into()), page: PageRequest::new() }).await;
    let backfill = page.items.iter().find(|backfill| backfill.backfill_id == id).unwrap();
    assert_eq!((backfill.schedule.as_deref(), backfill.input.clone()), (None, Some(json!({ "text": "x" }))));
}

// A start preview says when the date asked for is not one of the task's dates, and that the run
// would then be skipped.
#[tokio::test]
async fn a_start_preview_says_when_the_date_is_not_one_of_the_tasks_dates() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let start = |day: &str| {
        let day = NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap();
        Request::TasksStart {
            name: "dated_child".into(),
            request: input(json!({ "text": "x" })).for_date(day),
            idempotency_key: None,
            preview: true,
        }
    };

    let even: Preview = rpc.call(start("2030-01-08")).await;
    assert!(
        even.effects.iter().any(|effect| effect
            == "2030-01-08 is not one of dated_child's dates; the run would be skipped (even days are off)."),
        "{:?}",
        even.effects
    );
    let odd: Preview = rpc.call(start("2030-01-07")).await;
    assert!(!odd.effects.iter().any(|effect| effect.contains("not one of")), "{:?}", odd.effects);
}
