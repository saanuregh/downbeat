//! What the API shows of dated tasks: each run's date, a task's recent dates, the runs of one date,
//! and a backfill that names no schedule.

use crate::support;

use downbeat::rpc::types::{
    BackfillRequest, BackfillView, DateState, Done, ErrorCode, Page, PageRequest, RunStatus, RunView, RunsQuery,
    TaskView,
};
use downbeat::rpc::{Code, methods};
use downbeat_e2e::dated_tasks::odd_days;
use jiff::Span;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use serde_json::json;
use support::rpc::{local_rpc_without_worker, refusal};
use support::{Database, latest_odd_on_or_before, utc_today};
use uuid::Uuid;

fn before(day: Date, days: i32) -> Date {
    day.checked_sub(Span::new().days(days)).unwrap()
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x2000 + n)
}

/// The 30 dates up to `dated_child`'s default date, latest first. Told apart by its rule and not by counting
/// days, because the 1st after a 31st is odd too.
struct Dates {
    valid: Vec<Date>,
    off: Vec<Date>,
}

impl Dates {
    fn up_to_now() -> Dates {
        let latest = latest_odd_on_or_before(utc_today());
        let (valid, off) = (0..30).map(|days| before(latest, days)).partition(|date| odd_days(*date));
        Dates { valid, off }
    }
}

/// `dated_child`'s runs, by its valid dates, latest first:
/// - 0: queued; 1: running, after an older success;
/// - 2: succeeded after a failure; 3: failed after a success;
/// - 4: only skipped, which counts as decided.
///
/// The latest date that is off has a run too, which succeeded.
async fn seed(database: &Database, dates: &Dates) {
    let pool = &database.pool;
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
         VALUES ('00000000-0000-0000-0000-000000000d00', 'rules', 'dated_child')",
    )
    .execute(pool)
    .await
    .unwrap();
    for (n, state, date) in [(1, "queued", dates.valid[0]), (2, "running", dates.valid[1])] {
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
        .bind(date.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    }
    // (run, status, its date, minutes ago it finished)
    for (n, status, date, minutes_ago) in [
        (10, "succeeded", dates.valid[1], 60),
        (11, "failed", dates.valid[2], 60),
        (12, "succeeded", dates.valid[2], 30),
        (13, "succeeded", dates.valid[3], 60),
        (14, "failed", dates.valid[3], 30),
        (15, "skipped", dates.valid[4], 30),
        (16, "succeeded", dates.off[0], 30),
    ] {
        sqlx::query(
            "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                                               created_at, status, reason, started_at, finished_at, dry_run, for_date)
             VALUES ($1, 'dated_child', 'default', 0, now(), 'client', '00000000-0000-0000-0000-000000000d00',
                     now() - interval '1 minute' * $3, $2, 'Seeded.', now() - interval '1 minute' * $3,
                     now() - interval '1 minute' * $3, false, $4)",
        )
        .bind(id(n))
        .bind(status)
        .bind(f64::from(minutes_ago))
        .bind(date.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_dated_task_s_view_shows_each_recent_date_s_latest_run_or_why_it_has_none() {
    let database = Database::fresh().await;
    let dates = Dates::up_to_now();
    seed(&database, &dates).await;
    // A dry run did none of the date's work, so its success leaves the date missing.
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                                           created_at, status, reason, started_at, finished_at, dry_run, for_date)
         VALUES ($1, 'dated_child', 'default', 0, now(), 'client', '00000000-0000-0000-0000-000000000d00',
                 now(), 'succeeded', 'Seeded.', now(), now(), true, $2)",
    )
    .bind(id(17))
    .bind(dates.valid[5].to_sqlx())
    .execute(&database.pool)
    .await
    .unwrap();
    let rpc = local_rpc_without_worker(&database).await;

    let task = rpc.task("dated_child").await;
    assert!(task.reads_date && !task.latest_date_only, "{task:?}");
    assert_eq!(task.dates.as_deref(), Some("odd_days"));
    assert_eq!(task.recent_dates.len(), 30);
    assert_eq!(task.recent_dates.first().unwrap().date, before(dates.valid[0], 29));
    let on = |date| {
        let status = task.recent_dates.iter().find(|status| status.date == date).unwrap();
        (status.state, status.run_id)
    };
    assert_eq!(on(dates.valid[0]), (DateState::Queued, Some(id(1))));
    assert_eq!(on(dates.off[0]), (DateState::Off, None), "an off date stays off, whatever ran for it");
    assert_eq!(on(dates.valid[1]), (DateState::Running, Some(id(2))), "an unfinished run comes before history");
    assert_eq!(on(dates.valid[2]), (DateState::Succeeded, Some(id(12))));
    assert_eq!(on(dates.valid[3]), (DateState::Failed, Some(id(14))));
    assert_eq!(on(dates.valid[4]), (DateState::Skipped, Some(id(15))), "a skipped run decided the date");
    assert_eq!(on(dates.valid[5]), (DateState::Missing, None), "a dry run's success is not the date's work");
    assert_eq!(on(dates.off[1]), (DateState::Off, None));

    let listed: Vec<TaskView> = rpc.call(methods::TasksList {}).await;
    let listed = listed.iter().find(|task| task.name == "dated_child").unwrap();
    assert!(listed.reads_date && listed.recent_dates.is_empty(), "only the single-task view reads dates");
}

#[tokio::test]
async fn a_task_whose_function_takes_no_date_shows_its_dates_too() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let task = rpc.task("echo").await;
    assert_eq!((task.reads_date, task.latest_date_only, task.dates), (false, false, None));
    let today = utc_today();
    assert_eq!(task.recent_dates.len(), 30, "every date is one of its dates");
    assert_eq!(task.recent_dates.last().map(|day| (day.date, day.state)), Some((today, DateState::Missing)));
}

#[tokio::test]
async fn the_runs_of_one_date_need_the_task_and_carry_their_date() {
    let database = Database::fresh().await;
    let dates = Dates::up_to_now();
    seed(&database, &dates).await;
    let rpc = local_rpc_without_worker(&database).await;
    let (latest, retried, failed) = (dates.valid[0], dates.valid[2], dates.valid[3]);

    let page: Page<RunView> = rpc.call(methods::RunsList(RunsQuery::new().task("dated_child").for_date(retried))).await;
    let runs: Vec<(Uuid, Date)> = page.items.iter().map(|run| (run.run_id, run.for_date)).collect();
    assert_eq!(runs, [(id(12), retried), (id(11), retried)]);

    let page: Page<RunView> = rpc.call(methods::RunsList(RunsQuery::new().task("dated_child").for_date(latest))).await;
    let queued: Vec<(Uuid, RunStatus, Date)> =
        page.items.iter().map(|run| (run.run_id, run.status, run.for_date)).collect();
    assert_eq!(queued, [(id(1), RunStatus::Queued, latest)]);
    assert_eq!(rpc.run(id(1)).await.for_date, latest);
    assert_eq!(rpc.run(id(14)).await.for_date, failed);

    let refused = rpc.refused(methods::RunsList(RunsQuery::new().for_date(latest))).await;
    assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{refused}");
    assert!(refused.to_string().starts_with("filter by for_date only together with task ("), "{refused}");
}

#[tokio::test]
async fn a_backfill_without_a_schedule_shows_none_and_its_input() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let day = downbeat::date!("2030-01-01");
    let request = BackfillRequest::new("dated_child", day, day).input(json!({ "text": "x" }));
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");

    let page: Page<BackfillView> =
        rpc.call(methods::BackfillsList { task: Some("dated_child".into()), page: PageRequest::new() }).await;
    let backfill = page.items.iter().find(|backfill| backfill.backfill_id == id).unwrap();
    assert_eq!((backfill.schedule.as_deref(), backfill.input.clone()), (None, Some(json!({ "text": "x" }))));
}
