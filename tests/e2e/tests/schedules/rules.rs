//! Schedule rules (spec section 8, rules 2, 8 and 11): a rule's skip leaves no run and shows on the
//! calendar; catching up passes over skips; only occurrences the rule would run are reported
//! dropped; a delayed run waits, until a start that joins it ends the wait. Firing is driven one
//! engine step at a time with the `Firing` schedule group; the tests read stored facts, never the
//! wall clock, since the midnights they fire may be any day's.

use crate::support;

use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, Utc};
use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::CalendarDay;
use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::scheduling_tasks::{ALWAYS_SKIPS, STAGGER, STAGGER_EVERY, is_odd_day, on_the_clock};
use sqlx::PgPool;
use support::rpc::local_rpc_in;

use super::firing::{ago, due_only, events, fire, firing, instant, registered};

/// The occurrences a schedule fired, oldest first: each created a run, or joined one with the same
/// work (`odd_days` and `even_days` start the same task with the same input).
async fn due_times(pool: &PgPool, schedule: &str) -> Vec<DateTime<Utc>> {
    sqlx::query_scalar(
        "SELECT due_at FROM downbeat.run WHERE schedule = $1
         UNION ALL SELECT due_at FROM downbeat.occurrence_without_run WHERE schedule = $1
         ORDER BY due_at",
    )
    .bind(schedule)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Whether `odd_days` (`odd`) or `even_days` runs on `date`.
fn runs_on(odd: bool, date: NaiveDate) -> bool {
    is_odd_day(date) == odd
}

/// The schedule that runs on odd dates, or on even ones.
fn parity_schedule(odd: bool) -> &'static str {
    if odd { "odd_days" } else { "even_days" }
}

#[tokio::test]
async fn a_rule_s_skip_creates_no_run_and_reports_nothing_dropped() {
    let database = registered().await;
    let pool = &database.pool;
    due_only(pool, &["rule_always_skips"], ago(3 * 24 * 60)).await;
    fire(pool).await;

    assert!(due_times(pool, "rule_always_skips").await.is_empty());
    assert!(events(pool, "rule_always_skips", "occurrences_dropped").await.is_empty());
    let moved: bool = sqlx::query_scalar(
        "SELECT watermark > now() - interval '1 minute' FROM downbeat.schedule_state WHERE schedule = $1",
    )
    .bind("rule_always_skips")
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(moved, "the watermark moves past the skipped occurrences");
}

#[tokio::test]
async fn the_calendar_shows_a_day_the_rule_skips_entirely_as_off_with_the_reason() {
    let database = support::Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let day = downbeat::date!("2030-01-07");
    let calendar = rpc.call::<CalendarDay>(Request::CalendarGet { date: Some(day) }).await;

    let off = calendar.days_off.iter().find(|off| off.schedule == "rule_always_skips").expect("the day is off");
    assert_eq!(off.reason, format!("{ALWAYS_SKIPS} (the schedule's rule)"));
    assert!(calendar.entries.iter().all(|entry| entry.schedule != "rule_always_skips"), "no occurrence is listed");
}

// Rule 8: catching up walks the missed occurrences newest first and passes over each skip.
#[tokio::test]
async fn catching_up_passes_over_a_skipped_latest_occurrence_and_runs_the_one_before() {
    let database = registered().await;
    let pool = &database.pool;
    // At least the last two midnights are missed; each schedule skips one of them.
    due_only(pool, &["odd_days", "even_days"], ago(50 * 60)).await;
    fire(pool).await;

    let mut ran = Vec::new();
    for odd in [true, false] {
        let schedule = parity_schedule(odd);
        let due = due_times(pool, schedule).await;
        assert_eq!(due.len(), 1, "{schedule}: only one occurrence runs: {due:?}");
        assert_eq!(due[0].time(), NaiveTime::MIN, "{schedule} fires at midnight");
        assert!(runs_on(odd, due[0].date_naive()), "{schedule} ran {} on a date its rule skips", due[0]);
        ran.push(due[0]);
    }
    // The two ran on consecutive midnights, so one of them passed over the latest, which it skips.
    let (newest, other) = (ran[0].max(ran[1]), ran[0].min(ran[1]));
    assert_eq!(newest - other, TimeDelta::days(1), "{ran:?}");
}

// Rule 8: only occurrences the rule would have run are reported dropped.
#[tokio::test]
async fn the_dropped_count_leaves_out_the_occurrences_the_rule_skips() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(6 * 24 * 60 + 30);
    due_only(pool, &["odd_days", "even_days"], watermark).await;
    fire(pool).await;

    for odd in [true, false] {
        let schedule = parity_schedule(odd);
        let ran = due_times(pool, schedule).await[0];
        // Every midnight after the watermark and before the one that ran.
        let missed: Vec<NaiveDate> = (watermark.date_naive().succ_opt().unwrap().iter_days())
            .take_while(|date| *date < ran.date_naive())
            .collect();
        let would_run: Vec<NaiveDate> = missed.iter().copied().filter(|date| runs_on(odd, *date)).collect();
        assert!(would_run.len() < missed.len(), "{schedule}: some missed midnights are skipped: {missed:?}");
        let dropped = events(pool, schedule, "occurrences_dropped").await;
        assert_eq!(dropped.len(), 1, "{schedule}: {dropped:?}");
        assert_eq!(dropped[0]["count"], would_run.len(), "{schedule}: {}", dropped[0]);
        assert_eq!(dropped[0]["at_least"], false, "{schedule}: {}", dropped[0]);
        let midnight = |date: &NaiveDate| date.and_time(NaiveTime::MIN).and_utc();
        assert_eq!(instant(&dropped[0]["first"]), midnight(&would_run[0]), "{schedule}");
        assert_eq!(instant(&dropped[0]["last"]), midnight(would_run.last().unwrap()), "{schedule}");
    }
}

// Rule 11: a delayed `every` run expires one interval after its delayed start, not after its
// occurrence, so a long stagger still leaves it a whole interval to be claimed.
#[tokio::test]
async fn a_delayed_every_run_expires_one_interval_after_its_delayed_start() {
    let database = registered().await;
    let pool = &database.pool;
    due_only(pool, &["staggered_every"], ago(15)).await;
    fire(pool).await;

    let (due_at, run_at, expires_at): (DateTime<Utc>, DateTime<Utc>, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT due_at, run_at, expires_at FROM downbeat.run WHERE schedule = 'staggered_every'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        run_at,
        due_at + TimeDelta::from_std(STAGGER_EVERY).unwrap(),
        "it starts the delay after the occurrence"
    );
    assert_eq!(expires_at, Some(run_at + TimeDelta::minutes(10)), "an interval after its delayed start");
}

// Rule 11: a delayed run is created at its occurrence and waits; a start that joins it ends the
// wait.
#[tokio::test]
async fn a_delayed_run_waits_as_scheduled_later_and_a_start_that_joins_it_takes_the_earlier_start() {
    let database = registered().await;
    let pool = &database.pool;
    due_only(pool, &["staggered"], ago(25 * 60)).await;
    fire(pool).await;

    let (run_id, due_at, run_at, queued_because, expires): (
        uuid::Uuid,
        DateTime<Utc>,
        DateTime<Utc>,
        Option<String>,
        bool,
    ) = sqlx::query_as(
        "SELECT run_id, due_at, run_at, queued_because, expires_at IS NULL
               FROM downbeat.run WHERE schedule = 'staggered'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(due_at.time(), NaiveTime::MIN, "due at the occurrence");
    assert_eq!(run_at, due_at + TimeDelta::from_std(STAGGER).unwrap(), "it starts the delay after the occurrence");
    assert_eq!(queued_because.as_deref(), Some("scheduled_later"));
    assert!(expires, "a daily occurrence never expires");

    // The occurrence may be hours old, so its delay may be over; put its start an hour ahead, as a
    // longer delay would.
    sqlx::query("UPDATE downbeat.run SET run_at = now() + interval '1 hour' WHERE run_id = $1")
        .bind(run_id)
        .execute(pool)
        .await
        .unwrap();
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let joined = client.start(on_the_clock, ()).await.unwrap();
    assert_eq!(joined, downbeat::Started::Joined(run_id), "the same work joins the delayed run");

    let (started_by_now, waits_for_nothing): (bool, bool) =
        sqlx::query_as("SELECT run_at <= now(), queued_because IS NULL FROM downbeat.run WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(started_by_now, "the join's earlier start ends the delay");
    assert!(waits_for_nothing, "and with it the reason to wait");
}
