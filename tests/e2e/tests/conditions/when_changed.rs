//! `.when_changed()` on a link: a run the link started is skipped when its parents handed over what
//! they handed over behind its last success through that link for the date (per turn key with
//! `one_at_a_time_per`), compared without the fields left out of the comparison. Every other start
//! runs.

use crate::support;

use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done};
use downbeat_e2e::Text;
use downbeat_e2e::condition_tasks::*;
use downbeat_e2e::runtime_tasks::*;
use serde_json::json;
use sqlx::PgPool;
use support::rpc::{Rpc, input, local_rpc};
use support::{Database, SOON, date, eventually, finished, started_app};
use uuid::Uuid;

const FIRST_DAY: &str = "2030-01-03";
const SECOND_DAY: &str = "2030-01-04";

fn ran() -> (String, Option<String>) {
    ("succeeded".to_owned(), None)
}

fn unchanged() -> (String, Option<String>) {
    ("skipped".to_owned(), Some("parent_output_unchanged".to_owned()))
}

/// The run of `task` in this chain, once it has finished.
async fn finished_in_chain(pool: &PgPool, task: &str, chain: Uuid) -> support::Finished {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = '{task}' AND chain_id = '{chain}')"
    );
    eventually(pool, &sql, SOON).await;
    sqlx::query_as("SELECT * FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = $1 AND chain_id = $2")
        .bind(task)
        .bind(chain)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Starts `parent` for `day` with a reading of `value` taken at `read_at`, and answers how the
/// `rebuilds_when_changed` child of its chain ended.
async fn rebuilt_after(
    rpc: &Rpc,
    pool: &PgPool,
    parent: &str,
    value: &str,
    read_at: &str,
    day: &str,
) -> support::Finished {
    let reading = Reading { value: value.into(), read_at: read_at.into() };
    let started = rpc.start_task_with(parent, input(reading).for_date(date(day))).await;
    let parent = finished(pool, started.run_id(), SOON).await;
    assert_eq!(parent.status, "succeeded", "{}", parent.reason);
    finished_in_chain(pool, "rebuilds_when_changed", parent.chain_id).await
}

fn ending(run: &support::Finished) -> (String, Option<String>) {
    (run.status.clone(), run.skipped_because.clone())
}

#[tokio::test]
async fn when_changed_skips_a_child_whose_parent_handed_over_what_it_last_succeeded_after() {
    let database = Database::fresh().await;
    let (rpc, pool) = (local_rpc(&database).await, &database.pool);
    let rebuilt =
        async |value: &str| ending(&rebuilt_after(&rpc, pool, "reads_source", value, "09:00", FIRST_DAY).await);

    assert_eq!(rebuilt("a").await, ran(), "no success to compare with yet");
    let skipped = rebuilt_after(&rpc, pool, "reads_source", "a", "09:00", FIRST_DAY).await;
    assert_eq!(ending(&skipped), unchanged(), "the input is fixed, so only the parent's output can differ");
    let reason = "Skipped: what reads_source handed over is unchanged since the run at";
    assert!(skipped.reason.starts_with(reason), "{}", skipped.reason);
    assert_eq!(rebuilt("b").await, ran(), "the parent's output differs");
    assert_eq!(rebuilt("a").await, ran(), "the latest success came after `b`, so `a` counts as changed");
}

#[tokio::test]
async fn a_field_left_out_of_the_comparison_does_not_make_a_parent_s_output_differ() {
    let database = Database::fresh().await;
    let (rpc, pool) = (local_rpc(&database).await, &database.pool);
    let rebuilt =
        async |read_at: &str| ending(&rebuilt_after(&rpc, pool, "reads_source", "a", read_at, FIRST_DAY).await);

    assert_eq!(rebuilt("09:00").await, ran());
    assert_eq!(rebuilt("10:00").await, unchanged(), "`read_at` is not compared");
}

#[tokio::test]
async fn each_date_is_compared_with_its_own_last_success() {
    let database = Database::fresh().await;
    let (rpc, pool) = (local_rpc(&database).await, &database.pool);
    let rebuilt = async |day: &str| ending(&rebuilt_after(&rpc, pool, "reads_source", "a", "09:00", day).await);

    assert_eq!(rebuilt(FIRST_DAY).await, ran());
    assert_eq!(rebuilt(SECOND_DAY).await, ran(), "another date's success does not count");
    assert_eq!(rebuilt(FIRST_DAY).await, unchanged());
    assert_eq!(rebuilt(SECOND_DAY).await, unchanged());
}

#[tokio::test]
async fn a_start_a_retry_and_a_backfill_run_whatever_the_parents_handed_over() {
    let database = Database::fresh().await;
    let (rpc, pool) = (local_rpc(&database).await, &database.pool);
    let fixed = || Text { text: "rebuild".into() };

    assert_eq!(ending(&rebuilt_after(&rpc, pool, "reads_source", "a", "09:00", FIRST_DAY).await), ran());

    let started = rpc.start_task_with("rebuilds_when_changed", input(fixed()).for_date(date(FIRST_DAY))).await;
    let done = finished(pool, started.run_id(), SOON).await;
    assert_eq!((done.started_by.as_str(), done.status.as_str()), ("client", "succeeded"), "{}", done.reason);

    let skipped = rebuilt_after(&rpc, pool, "reads_source", "a", "09:00", FIRST_DAY).await;
    assert_eq!(ending(&skipped), unchanged());
    let retried = rpc.retry(skipped.run_id).await.unwrap();
    let done = finished(pool, retried, SOON).await;
    assert_eq!((done.started_by.as_str(), done.status.as_str()), ("client", "succeeded"), "{}", done.reason);

    let request = BackfillRequest::new("rebuilds_when_changed", date(FIRST_DAY), date(FIRST_DAY)).input(json!(fixed()));
    let backfill: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    let id = backfill.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;
    let backfilled: (String,) = sqlx::query_as(
        "SELECT status FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'rebuilds_when_changed' AND started_by = 'backfill'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(backfilled.0, "succeeded");
}

#[tokio::test]
async fn only_successes_through_the_same_link_are_compared() {
    let database = Database::fresh().await;
    let (rpc, pool) = (local_rpc(&database).await, &database.pool);
    let rebuilt = async |parent: &str| ending(&rebuilt_after(&rpc, pool, parent, "a", "09:00", FIRST_DAY).await);

    assert_eq!(rebuilt("reads_other_source").await, ran());
    assert_eq!(rebuilt("reads_source").await, ran(), "a success through the other link is no baseline");
    assert_eq!(rebuilt("reads_other_source").await, ran(), "the other link does not compare");
    assert_eq!(
        rebuilt("reads_source").await,
        unchanged(),
        "compared with the last success through its own link, though a later one came through the other"
    );
}

#[tokio::test]
async fn when_changed_with_one_at_a_time_per_compares_only_successes_with_the_same_turn_key() {
    let (database, client, _app) = started_app().await;
    let child_of = |key: &'static str, value: &'static str, fail: bool| {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let parent = client
                .start(keyed_parent, Keyed { key: key.into(), value: value.into(), fail })
                .await
                .unwrap()
                .run_id();
            let chain = finished(&pool, parent, SOON).await.chain_id;
            ending(&finished_in_chain(&pool, "changed_per_key", chain).await)
        }
    };

    assert_eq!(child_of("a", "one", false).await, ran());
    assert_eq!(child_of("b", "two", false).await, ran());
    assert_eq!(child_of("a", "one", false).await, unchanged(), "compared with key a's last success, not b's");
    assert_eq!(child_of("b", "two", false).await, unchanged());

    assert_eq!(child_of("a", "three", true).await.0, "failed");
    assert_eq!(child_of("a", "three", false).await, ran(), "a failed run after the same output does not count");
    assert_eq!(child_of("a", "three", false).await, unchanged());
}

// Turn keys are indexed, and Postgres refuses an index entry over a few kilobytes.
#[tokio::test]
async fn a_very_long_one_at_a_time_per_value_still_takes_turns() {
    let (database, client, _app) = started_app().await;
    // Random text, since Postgres compresses a repeated one to a few bytes.
    let long: String = (0..600).map(|_| uuid::Uuid::new_v4().simple().to_string()).collect();
    let child = async || {
        let input = Keyed { key: long.clone(), value: "same".into(), fail: false };
        let parent = client.start(keyed_parent, input).await.unwrap().run_id();
        let chain = finished(&database.pool, parent, SOON).await.chain_id;
        ending(&finished_in_chain(&database.pool, "changed_per_key", chain).await)
    };

    assert_eq!(child().await, ran());
    assert_eq!(child().await, unchanged(), "compared with the last success of the same long value");
}

// A dry run's success is not the last success.
#[tokio::test]
async fn when_changed_ignores_a_dry_run_success() {
    let (database, client, _app) = started_app().await;
    let child_of = |dry: bool| {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let start = client.start(rehearses_a_change, Text { text: "same".into() });
            let parent = if dry { start.dry_run().await } else { start.await }.unwrap().run_id();
            let chain = finished(&pool, parent, SOON).await.chain_id;
            ending(&finished_in_chain(&pool, "changed_after_rehearsal", chain).await)
        }
    };

    assert_eq!(child_of(true).await, ran(), "the dry run");
    assert_eq!(child_of(false).await, ran(), "the dry run's success is not a baseline");
    assert_eq!(child_of(false).await, unchanged());
}
