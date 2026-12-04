//! The daily report: each job's recent days, counted from the history, and yesterday's failures.

use crate::support;

use downbeat_client::types::{FailedBecause, MarkSucceededRequest};
use downbeat_client::{Error, Scope};
use downbeat_e2e::Text;
use support::{Database, SOON, eventually, finished, with_api};
use uuid::Uuid;

/// Moves finished runs back by whole days, as if they had run then.
async fn move_back(database: &Database, runs: &[Uuid], days: i32) {
    sqlx::query(
        "UPDATE downbeat.run_history SET finished_at = finished_at - make_interval(days => $2),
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
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let mut echoes = Vec::new();
    for text in ["a", "b", "c"] {
        let started = client.start("echo", &Text { text: text.into() }).send().await.unwrap();
        echoes.push(started.run_id());
    }
    let panicked = client.start("panics", &()).send().await.unwrap().run_id();
    for run in echoes.iter().chain([&panicked]) {
        finished(&database.pool, *run, SOON).await;
    }
    move_back(&database, &[echoes[0], panicked], 1).await;

    let summary = client.report(7).await.unwrap();
    assert_eq!(summary.zone, "UTC");
    assert_eq!(summary.days.len(), 7);
    let today = *summary.days.last().unwrap();
    assert_eq!(today, chrono::Utc::now().date_naive());

    assert_eq!(summary.jobs[0].job, "panics", "a job that failed yesterday comes first");
    let panics = &summary.jobs[0].days;
    assert_eq!(panics.len(), 7);
    assert_eq!((panics[5].failed, panics[5].failure_rate), (1, Some(1.0)));
    assert_eq!(panics[6].failed, 0);

    let echo = &summary.jobs.iter().find(|job| job.job == "echo").unwrap().days;
    assert_eq!((echo[5].succeeded, echo[6].succeeded), (1, 2));
    assert_eq!(echo[6].failure_rate, Some(0.0));
    assert!(echo[6].median_seconds.is_some() && echo[6].longest_seconds.is_some());
    assert_eq!(echo[4].failure_rate, None, "a day without runs has no rate");

    let idle = summary.jobs.iter().find(|job| job.job == "hungry").expect("a registered job with no runs is listed");
    assert!(idle.days.iter().all(|day| day.succeeded + day.failed == 0));

    let failures: Vec<Uuid> = summary.failed_yesterday.iter().map(|run| run.run_id).collect();
    assert_eq!(failures, [panicked]);
    assert_eq!(summary.failed_yesterday[0].failed_because, Some(FailedBecause::Panic));
}

#[tokio::test]
async fn report_counts_and_lists_yesterdays_warned_runs_but_not_marked_ones() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let warned = client.start("warns", &Text { text: "a,b".into() }).send().await.unwrap().run_id();
    let today = client.start("warns", &Text { text: "c".into() }).send().await.unwrap().run_id();
    let marked = client.start("warns_then_fails", &()).send().await.unwrap().run_id();
    for run in [warned, today, marked] {
        finished(&database.pool, run, SOON).await;
    }
    client.mark_succeeded(marked, &MarkSucceededRequest::new("fixed by hand")).send().await.unwrap();
    move_back(&database, &[warned, marked], 1).await;

    let summary = client.report(7).await.unwrap();
    let warns = &summary.jobs.iter().find(|job| job.job == "warns").unwrap().days;
    assert_eq!((warns[5].succeeded, warns[5].warned), (1, 1));
    assert_eq!((warns[6].succeeded, warns[6].warned), (1, 1));
    let marked_days = &summary.jobs.iter().find(|job| job.job == "warns_then_fails").unwrap().days;
    assert_eq!((marked_days[5].succeeded, marked_days[5].warned), (1, 0), "a marked run is not counted as warned");

    let listed: Vec<Uuid> = summary.warned_yesterday.iter().map(|run| run.run_id).collect();
    assert_eq!(listed, [warned], "only yesterday's, and not the marked run");
    assert_eq!(summary.warned_yesterday[0].reason, "Succeeded with 2 warnings; the first: a skipped.");
    assert!(summary.failed_yesterday.is_empty(), "a marked run is no longer failed");
}

#[tokio::test]
async fn report_shows_every_job_to_a_read_token() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let panicked = client.start("panics", &()).send().await.unwrap().run_id();
    finished(&database.pool, panicked, SOON).await;
    move_back(&database, &[panicked], 1).await;

    let reader = client.acting_for("viewer", Scope::Read);
    let summary = reader.report(7).await.unwrap();
    let jobs: Vec<&str> = summary.jobs.iter().map(|job| job.job.as_str()).collect();
    assert!(jobs.contains(&"echo") && jobs.contains(&"panics"), "{jobs:?}");
    let failures: Vec<Uuid> = summary.failed_yesterday.iter().map(|run| run.run_id).collect();
    assert_eq!(failures, [panicked]);
}

#[tokio::test]
async fn report_refuses_days_outside_one_to_thirty() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    for days in [0, 31] {
        let refused = client.report(days).await.unwrap_err();
        assert!(matches!(refused, Error::Api { status: 400, .. }), "{days}: {refused}");
    }
    assert_eq!(client.report(30).await.unwrap().days.len(), 30);
}

#[tokio::test]
async fn the_report_counts_only_kept_history() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let mut runs = Vec::new();
    for text in ["a", "b", "c", "d"] {
        runs.push(client.start("echo", &Text { text: text.into() }).send().await.unwrap().run_id());
    }
    // One after the other: a second start while the first waits would join it.
    for _ in 0..2 {
        let run = client.start("panics", &()).send().await.unwrap().run_id();
        finished(&database.pool, run, SOON).await;
        runs.push(run);
    }
    for run in &runs {
        finished(&database.pool, *run, SOON).await;
    }
    // The links' runs (echo starts shout) end too, and every callback is delivered.
    eventually(
        &database.pool,
        "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run)
            AND NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)",
        SOON,
    )
    .await;
    let everything: Vec<Uuid> =
        sqlx::query_scalar("SELECT run_id FROM downbeat.run_history").fetch_all(&database.pool).await.unwrap();
    move_back(&database, &everything, 1).await;

    // Every chain is past its retention.
    sqlx::query("UPDATE downbeat.chain SET started_at = now() - interval '10 years'")
        .execute(&database.pool)
        .await
        .unwrap();
    downbeat::measure::prune(&database.pool, downbeat_e2e::definition()).await.unwrap();
    let kept = |job: &str, status: &str| {
        let pool = database.pool.clone();
        let (job, status) = (job.to_owned(), status.to_owned());
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM downbeat.run_history
                  WHERE job_name = $1 AND status = $2 AND NOT dry_run",
            )
            .bind(job)
            .bind(status)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let (echo_kept, panics_kept) = (kept("echo", "succeeded").await, kept("panics", "failed").await);
    // A chain holding a job's latest success stays, so one panics chain (its on_failure run) stays.
    assert!(echo_kept < 4 && panics_kept < 2, "some runs were pruned: {echo_kept} echo, {panics_kept} panics");

    let report = client.report(7).await.unwrap();
    let yesterday = |job: &str| {
        let day = &report.jobs.iter().find(|row| row.job == job).unwrap().days[5];
        (day.succeeded, day.failed)
    };
    assert_eq!(yesterday("echo").0, echo_kept);
    assert_eq!(yesterday("panics").1, panics_kept);
}
