//! The daily report: each task's recent days, counted from the history, and yesterday's runs that
//! need attention.

use crate::support;

use downbeat::Event;
use downbeat::rpc::types::{Done, ErrorCode, FailedBecause, MarkSucceededRequest, RunStatus};
use downbeat::rpc::{Code, methods};
use downbeat_e2e::{Number, Text};
use support::rpc::{fresh_local_rpc, input, local_rpc_without_worker, refusal};
use support::schedules::seed_retry;
use support::{Database, Ended, SOON, ended_yesterday, eventually, finished, seed_history};
use uuid::Uuid;

/// Moves finished runs back by whole days, as if they had run then.
async fn move_back(database: &Database, runs: &[Uuid], days: i32) {
    sqlx::query(
        "UPDATE downbeat.run SET finished_at = finished_at - make_interval(days => $2),
                started_at = started_at - make_interval(days => $2)
          WHERE run_id = ANY($1)",
    )
    .bind(runs)
    .bind(days)
    .execute(&database.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn report_counts_each_day_and_lists_yesterdays_failures() {
    let (database, rpc) = fresh_local_rpc().await;
    let mut echoes = Vec::new();
    for text in ["a", "b", "c"] {
        let started = rpc.start_task_with("echo", input(&Text { text: text.into() })).await;
        echoes.push(started.run_id());
    }
    let panicked = rpc.start_task_with("panics", input(())).await.run_id();
    for run in echoes.iter().chain([&panicked]) {
        finished(&database.pool, *run, SOON).await;
    }
    move_back(&database, &[echoes[0], panicked], 1).await;

    let summary = rpc.call(methods::ReportGet { days: Some(7) }).await;
    assert_eq!(summary.zone, "UTC");
    assert_eq!(summary.days.len(), 7);
    let today = *summary.days.last().unwrap();
    assert_eq!(today, support::utc_today());

    assert_eq!(summary.tasks[0].task, "panics", "a task that failed yesterday comes first");
    let panics = &summary.tasks[0].days;
    assert_eq!(panics.len(), 7);
    assert_eq!((panics[5].failed, panics[5].failure_rate), (1, Some(1.0)));
    assert_eq!(panics[6].failed, 0);

    let echo = &summary.tasks.iter().find(|task| task.task == "echo").unwrap().days;
    assert_eq!((echo[5].succeeded, echo[6].succeeded), (1, 2));
    assert_eq!(echo[6].failure_rate, Some(0.0));
    assert!(echo[6].median_seconds.is_some() && echo[6].longest_seconds.is_some());
    assert_eq!(echo[4].failure_rate, None, "a day without runs has no rate");

    let idle =
        summary.tasks.iter().find(|task| task.task == "single").expect("a registered task with no runs is listed");
    assert!(idle.days.iter().all(|day| day.succeeded + day.failed == 0));

    let failures: Vec<Uuid> = summary.failed_yesterday.iter().map(|run| run.run_id).collect();
    assert_eq!(failures, [panicked]);
    assert_eq!(summary.failed_yesterday[0].failed_because, Some(FailedBecause::Panic));
}

#[tokio::test]
async fn report_counts_and_lists_yesterdays_warned_runs_but_not_marked_ones() {
    let (database, rpc) = fresh_local_rpc().await;
    let warned = rpc.start_task_with("warns", input(&Text { text: "a,b".into() })).await.run_id();
    let today = rpc.start_task_with("warns", input(&Text { text: "c".into() })).await.run_id();
    let marked = rpc.start_task_with("warns_then_fails", input(())).await.run_id();
    for run in [warned, today, marked] {
        finished(&database.pool, run, SOON).await;
    }
    let mark = MarkSucceededRequest::new("fixed by hand");
    let _: Done = rpc.call(methods::RunsMarkSucceeded { id: marked, request: mark }).await;
    move_back(&database, &[warned, marked], 1).await;

    let summary = rpc.call(methods::ReportGet { days: Some(7) }).await;
    let warns = &summary.tasks.iter().find(|task| task.task == "warns").unwrap().days;
    assert_eq!((warns[5].succeeded, warns[5].warned), (1, 1));
    assert_eq!((warns[6].succeeded, warns[6].warned), (1, 1));
    let marked_days = &summary.tasks.iter().find(|task| task.task == "warns_then_fails").unwrap().days;
    assert_eq!((marked_days[5].succeeded, marked_days[5].warned), (1, 0), "a marked run is not counted as warned");

    let listed: Vec<Uuid> = summary.warned_yesterday.iter().map(|run| run.run_id).collect();
    assert_eq!(listed, [warned], "only yesterday's, and not the marked run");
    assert_eq!(summary.warned_yesterday[0].reason, "Succeeded with 2 warnings; the first: a skipped.");
    assert!(summary.failed_yesterday.is_empty(), "a marked run is no longer failed");
}

#[tokio::test]
async fn every_run_of_yesterday_that_needs_attention_is_listed_once_and_no_other_run_is() {
    let (database, rpc) = fresh_local_rpc().await;
    let cases = [
        Ended::new("single", "failed"),
        Ended { dry_run: true, ..Ended::new("single", "failed") },
        Ended::new("shout", "expired"),
        Ended { expired_quietly: true, ..Ended::new("shout", "expired") },
        Ended { dry_run: true, ..Ended::new("shout", "expired") },
        Ended { warned: true, ..Ended::new("echo", "succeeded") },
        Ended { warned: true, marked: true, ..Ended::new("echo", "succeeded") },
        Ended::new("echo", "succeeded"),
        Ended::new("echo", "skipped"),
        Ended::new("echo", "cancelled"),
    ];
    let mut runs = Vec::new();
    for ended in cases {
        runs.push((ended, ended_yesterday(&database.pool, ended).await));
    }

    let report = rpc.call(methods::ReportGet { days: Some(7) }).await;
    let listed: Vec<uuid::Uuid> = report
        .failed_yesterday
        .iter()
        .map(|run| run.run_id)
        .chain(report.expired_yesterday.iter().map(|run| run.run_id))
        .chain(report.warned_yesterday.iter().map(|run| run.run_id))
        .collect();
    let mut needing_attention = 0;
    for (ended, run) in runs {
        let needs_attention = Event::Finished(rpc.run(run).await).needs_attention();
        let times = listed.iter().filter(|id| **id == run).count();
        assert_eq!(times, usize::from(needs_attention), "{ended:?} is listed {times} times");
        needing_attention += usize::from(needs_attention);
    }
    assert_eq!(needing_attention, 3, "a failure, a loud expiry and a warned run");
    assert_eq!(listed.len(), needing_attention, "no other run is listed");
    assert_eq!(report.expired_yesterday.len(), 1);

    let yesterday = |task: &str| report.tasks.iter().find(|row| row.task == task).unwrap().days[5].clone();
    let shout = yesterday("shout");
    assert_eq!((shout.expired, shout.expired_needing_attention), (2, 1), "dry runs are not counted");
    assert_eq!(yesterday("echo").expired_needing_attention, 0);
    let order: Vec<&str> = report.tasks.iter().map(|row| row.task.as_str()).collect();
    assert_eq!(order[..2], ["single", "shout"], "failures first, then expiries that need attention");
    assert!(order[2..].is_sorted(), "then the rest by name, warned runs not moving a task up: {order:?}");
}

/// Yesterday's failures say what became of their latest retry, whenever it was made. The counts stay: a
/// failure happened, fixed or not.
#[tokio::test]
async fn the_report_says_what_became_of_a_retried_failure() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let pool = &database.pool;
    let console = support::Console::new(&rpc.base);
    let failed = async || ended_yesterday(pool, Ended::new("single", "failed")).await;
    let (open, fixed, undone, waiting, twice) =
        (failed().await, failed().await, failed().await, failed().await, failed().await);
    let fix = seed_retry(pool, fixed, "asha@example.com", RunStatus::Succeeded).await;
    seed_retry(pool, undone, "asha@example.com", RunStatus::Cancelled).await;
    let queued = seed_retry(pool, waiting, "asha@example.com", RunStatus::Queued).await;
    let again = seed_retry(pool, twice, "ravi@example.com", RunStatus::Failed).await;
    // The second try failed yesterday too, a run of its own in the list.
    sqlx::query("UPDATE downbeat.run SET finished_at = (SELECT finished_at FROM downbeat.run WHERE run_id = $2) WHERE run_id = $1")
        .bind(again)
        .bind(twice)
        .execute(pool)
        .await
        .unwrap();

    let report = rpc.call(methods::ReportGet { days: Some(7) }).await;
    let became = |id: Uuid| {
        let run = report.failed_yesterday.iter().find(|run| run.run_id == id).unwrap();
        (run.retry.as_ref().map(|retry| (retry.run_id, retry.status)), run.retried_by.as_deref())
    };
    assert_eq!(became(open), (None, None));
    assert_eq!(became(fixed), (Some((fix, RunStatus::Succeeded)), Some("asha@example.com")));
    assert_eq!(became(undone), (None, None), "a cancelled retry did nothing");
    assert_eq!(became(waiting), (Some((queued, RunStatus::Queued)), Some("asha@example.com")));
    assert_eq!(became(twice), (Some((again, RunStatus::Failed)), Some("ravi@example.com")));
    assert_eq!(became(again), (None, None));
    let single = report.tasks.iter().find(|row| row.task == "single").unwrap();
    assert_eq!(single.days[5].failed, 6, "fixed or not");

    let page = console.page("/report").await;
    assert_eq!(page.text("failed-now").as_deref(), Some("3 still failed · 1 being retried · 1 fixed"));
    let retried = page.texts("retried");
    assert_eq!(retried.len(), 6, "a line a failed run: {retried:?}");
    assert!(retried.iter().any(|text| text.starts_with("succeeded ") && text.ends_with(" · by asha")), "{retried:?}");
    assert_eq!(retried.iter().filter(|text| *text == "–").count(), 3, "{retried:?}");
    assert!(page.texts("retry").is_empty(), "a report has nothing to press");

    assert_eq!([page.text("expired-now"), page.text("warned-now")], [None, None], "nothing to say of these");

    // Each list stops at fifty, and says so.
    for _ in 6..51 {
        failed().await;
    }
    for _ in 0..51 {
        ended_yesterday(pool, Ended::new("shout", "expired")).await;
        ended_yesterday(pool, Ended { warned: true, ..Ended::new("single", "succeeded") }).await;
    }
    let page = console.page("/report").await;
    let failed_now = page.text("failed-now").unwrap();
    assert!(failed_now.starts_with("newest 50 · "), "{failed_now}");
    assert_eq!(page.text("expired-now").as_deref(), Some("newest 50"));
    assert_eq!(page.text("warned-now").as_deref(), Some("newest 50"));
}

// The index holds only runs that need attention, so each list reads a handful of entries instead
// of walking every run of yesterday.
#[tokio::test]
async fn the_reports_lists_of_yesterday_read_the_attention_index() {
    let database = Database::fresh().await;
    seed_history(&database, &["echo".to_owned(), "shout".to_owned()], 3, 1500).await;
    for ended in [
        Ended::new("single", "failed"),
        Ended::new("single", "expired"),
        Ended { expired_quietly: true, ..Ended::new("single", "expired") },
        Ended { warned: true, ..Ended::new("single", "succeeded") },
    ] {
        ended_yesterday(&database.pool, ended).await;
    }
    sqlx::query("ANALYZE downbeat.run").execute(&database.pool).await.unwrap();

    let today = support::utc_today();
    let yesterday = today.yesterday().unwrap();
    let plans = downbeat::measure::report_list_plans(&database.pool, "UTC", (yesterday, today)).await.unwrap();
    assert_eq!(plans.len(), 3, "failed, expired and warned");
    for plan in plans {
        assert!(plan.contains("run_attention"), "{plan}");
    }
}

#[tokio::test]
async fn report_refuses_days_outside_one_to_thirty() {
    let (_database, rpc) = fresh_local_rpc().await;
    for days in [0, 31] {
        let refused = rpc.refused(methods::ReportGet { days: Some(days) }).await;
        assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{days}: {refused}");
    }
    assert_eq!(rpc.call(methods::ReportGet { days: Some(30) }).await.days.len(), 30);
}

#[tokio::test]
async fn the_report_counts_only_kept_history() {
    let (database, rpc) = fresh_local_rpc().await;
    let mut runs = Vec::new();
    for n in [1, 2, 3, 4] {
        let run = rpc.start_task_with("kept_for_an_hour", input(&Number { n })).await.run_id();
        finished(&database.pool, run, SOON).await;
        runs.push(run);
    }
    eventually(&database.pool, support::ALL_DELIVERED, SOON).await;
    move_back(&database, &runs, 1).await;
    let yesterday = async || {
        let report = rpc.call(methods::ReportGet { days: Some(7) }).await;
        report
            .tasks
            .iter()
            .find(|row| row.task == "kept_for_an_hour")
            .map(|row| (row.days[5].succeeded, row.days[5].failed))
    };
    assert_eq!(yesterday().await, Some((2, 2)));

    sqlx::query("UPDATE downbeat.chain SET started_at = started_at - interval '1 day'")
        .execute(&database.pool)
        .await
        .unwrap();
    downbeat::measure::prune(&database.pool, downbeat_e2e::definition()).await.unwrap();

    assert_eq!(yesterday().await, Some((1, 0)), "only the task's latest success is kept");
}
