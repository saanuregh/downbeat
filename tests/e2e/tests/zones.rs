//! The test product with its definition in a zone whose date is not UTC's while the test runs, so
//! the rules that read a zone are seen apart from UTC: the report's days, the calendar's default
//! date, Run now's date and a run's `today()`.

use crate::support;

use chrono::{NaiveDate, Timelike, Utc};
use downbeat::InAppClient;
use downbeat_client::types::{CalendarDay, Report};
use downbeat_e2e::{definition, tells_today};
use support::{App, Database, SOON, Signer, finished};

/// A zone whose date differs from UTC's for at least the next hour: UTC+14 from 10:00 UTC,
/// otherwise UTC-11. A zone that shares UTC's date for part of the day would let a mix-up of
/// local and UTC dates pass then.
fn zone_off_utcs_date() -> &'static str {
    if Utc::now().hour() >= 10 { "Pacific/Kiritimati" } else { "Pacific/Pago_Pago" }
}

/// The product without a worker, in this environment and zone, with its API's base URL.
async fn in_zone(database: &Database, environment: &str, zone: &str) -> (App, downbeat_client::Client, String) {
    support::without_worker_in(database, environment, &[("E2E_ZONE", zone)]).await
}

async fn local_today(database: &Database, zone: &str) -> NaiveDate {
    sqlx::query_scalar("SELECT (now() AT TIME ZONE $1)::date").bind(zone).fetch_one(&database.pool).await.unwrap()
}

/// One finished `noop` run, finished at this local time on this local date.
async fn finished_at_local(database: &Database, zone: &str, date: NaiveDate, time: &str) {
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_job, started_by, started_at)
                    VALUES (gen_random_uuid(), 'basics', 'noop', 'program', ($1::date + $2::time) AT TIME ZONE $3)
                    RETURNING chain_id, started_at)
         INSERT INTO downbeat.run_history (run_id, job_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           status, reason, finished_at)
         SELECT gen_random_uuid(), 'noop', 'default', 0, started_at, 'program', chain_id, started_at, 'succeeded', 'Succeeded.', started_at
           FROM c",
    )
    .bind(date)
    .bind(time)
    .bind(zone)
    .execute(&database.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn the_report_counts_runs_by_local_day() {
    // A second try covers the local date changing during the first.
    for _ in 0..2 {
        let zone = zone_off_utcs_date();
        let database = Database::fresh().await;
        let (_app, client, _) = in_zone(&database, "test", zone).await;
        let today = local_today(&database, zone).await;
        let yesterday = today.pred_opt().unwrap();
        // More than ten hours from UTC, these fall in other UTC dates' groups, so counting by UTC
        // date would not give 2 and 1.
        finished_at_local(&database, zone, yesterday, "00:10").await;
        finished_at_local(&database, zone, yesterday, "23:50").await;
        finished_at_local(&database, zone, today, "00:10").await;

        let report: Report = client.report(2).await.unwrap();
        if local_today(&database, zone).await != today {
            continue;
        }
        assert_eq!(report.zone, zone);
        assert_eq!(report.days, [yesterday, today]);
        let noop = &report.jobs.iter().find(|job| job.job == "noop").unwrap().days;
        assert_eq!((noop[0].succeeded, noop[1].succeeded), (2, 1));
        return;
    }
    panic!("the local date changed during both tries");
}

#[tokio::test]
async fn the_calendar_defaults_to_today_in_the_definitions_zone() {
    let zone = zone_off_utcs_date();
    let database = Database::fresh().await;
    let (_app, _client, base) = in_zone(&database, "test", zone).await;
    for _ in 0..2 {
        let today = local_today(&database, zone).await;
        let day: CalendarDay = Signer::local(&base).get("/v1/calendar").await;
        if local_today(&database, zone).await != today {
            continue;
        }
        assert_eq!(day.date, today);
        return;
    }
    panic!("the local date changed during both tries");
}

#[tokio::test]
async fn run_now_takes_the_date_in_the_schedules_zone() {
    let zone = zone_off_utcs_date();
    let database = Database::fresh().await;
    // `fails_on_its_day` is dated, for its occurrence's date, and has no zone of its own, so it is
    // in the definition's; it fires only in `rules`, and without a worker the run stays queued.
    let (_app, client, _) = in_zone(&database, "rules", zone).await;
    for _ in 0..2 {
        let today = local_today(&database, zone).await;
        let run = client.start_schedule("fails_on_its_day").send().await.unwrap().run_id();
        if local_today(&database, zone).await != today {
            continue;
        }
        let for_date: Option<NaiveDate> = sqlx::query_scalar("SELECT for_date FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
        assert_eq!(for_date, Some(today));
        return;
    }
    panic!("the local date changed during both tries");
}

#[tokio::test]
async fn a_run_reads_today_in_the_definitions_zone() {
    let zone = zone_off_utcs_date();
    let database = Database::fresh().await;
    let _app = App::with_env(&database, &["worker", "--queues", "default=1"], "test", &[("E2E_ZONE", zone)]);
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    for _ in 0..2 {
        let today = local_today(&database, zone).await;
        let run = client.start(tells_today, ()).await.unwrap();
        let done = finished(&database.pool, run.run_id(), SOON).await;
        if local_today(&database, zone).await != today {
            continue;
        }
        assert_eq!(done.output, Some(serde_json::json!(today)));
        return;
    }
    panic!("the local date changed during both tries");
}
