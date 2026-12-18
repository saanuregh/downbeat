//! Firing and registering schedules, one engine step
//! at a time against a real database, with no app running, with the `Firing` schedule group. A test
//! moves a schedule's watermark into the past to stand for missed time, then fires once.

use crate::support;

use downbeat_e2e::{ScheduleGroup, definition_for};
use std::time::Duration;

use downbeat::measure;
use downbeat_e2e::scheduling_tasks::CROWD;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::PgPool;
use support::{Database, utc_date, utc_midnight, utc_today};

/// The test product with the schedules that fire all day.
pub(super) fn firing() -> downbeat::Definition<downbeat_e2e::AppState> {
    definition_for(ScheduleGroup::Firing)
}

pub(super) async fn registered() -> Database {
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, firing()).await.unwrap();
    database
}

pub(super) async fn register(pool: &PgPool) {
    measure::register_schedules(pool, firing()).await.unwrap();
}

pub(super) async fn fire(pool: &PgPool) {
    measure::fire_due_schedules(pool, firing()).await.unwrap();
}

/// Makes only these schedules due, each with this watermark.
pub(super) async fn due_only(pool: &PgPool, schedules: &[&str], watermark: Timestamp) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(schedules)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $2 WHERE schedule = ANY($1)")
        .bind(schedules)
        .bind(watermark.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
}

/// This many minutes ago, to the whole second. The definition's zone is UTC.
pub(super) fn ago(minutes: i64) -> Timestamp {
    let at = Timestamp::now() - SignedDuration::from_mins(minutes);
    Timestamp::from_second(at.as_second()).unwrap()
}

/// The latest ten-minute mark, the latest occurrence of the schedules that fire every ten
/// minutes. Waits briefly only when now is within a few seconds of a mark, so a test that fires
/// soon after sees the same latest occurrence.
pub(super) async fn latest_mark() -> Timestamp {
    let now = Timestamp::now();
    let dt = TimeZone::UTC.to_datetime(now);
    let into = i64::from(dt.minute() % 10) * 60 + i64::from(dt.second());
    if !(2..=595).contains(&into) {
        let wait = u64::try_from((602 - into).rem_euclid(600)).unwrap().max(1);
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
    let now = Timestamp::now();
    let dt = TimeZone::UTC.to_datetime(now);
    let into = i64::from(dt.minute() % 10) * 60 + i64::from(dt.second());
    Timestamp::from_second(now.as_second() - into).unwrap()
}

/// Turns a schedule off on these dates, straight into the override table.
pub(super) async fn turn_off(pool: &PgPool, schedule: &str, dates: &[Date]) {
    for date in dates {
        sqlx::query(
            "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
             VALUES ($1, $2, 'test', 'test') ON CONFLICT DO NOTHING",
        )
        .bind(schedule)
        .bind(date.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    }
}

/// The `due_at` and `expires_at` of each run a schedule created, in order.
pub(super) async fn runs(pool: &PgPool, schedule: &str) -> Vec<(Timestamp, Option<Timestamp>)> {
    let rows: Vec<(jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>)> = sqlx::query_as(
        "SELECT due_at, expires_at FROM downbeat.run WHERE finished_at IS NULL AND schedule = $1 ORDER BY due_at",
    )
    .bind(schedule)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(due_at, expires_at)| (due_at.to_jiff(), expires_at.map(jiff_sqlx::Timestamp::to_jiff)))
        .collect()
}

/// The details of the events of this kind recorded for a schedule.
pub(super) async fn events(pool: &PgPool, schedule: &str, event: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit WHERE action = 'event' AND schedule = $1 AND detail->>'event' = $2 ORDER BY audit_id",
    )
    .bind(schedule)
    .bind(event)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// A column of the schedule's state, in seconds after the database's now; `None` when null.
pub(super) async fn seconds_from_now(pool: &PgPool, schedule: &str, column: &str) -> Option<f64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT extract(epoch FROM {column} - now())::float8 FROM downbeat.schedule_state WHERE schedule = $1"
    )))
    .bind(schedule)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(super) async fn state(pool: &PgPool, schedule: &str) -> (Timestamp, Option<Timestamp>) {
    let (watermark, next_due_at): (jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>) =
        sqlx::query_as("SELECT watermark, next_due_at FROM downbeat.schedule_state WHERE schedule = $1")
            .bind(schedule)
            .fetch_one(pool)
            .await
            .unwrap();
    (watermark.to_jiff(), next_due_at.map(jiff_sqlx::Timestamp::to_jiff))
}

pub(super) fn instant(value: &Value) -> Timestamp {
    value.as_str().unwrap().parse().unwrap()
}

pub(super) fn close_to(seconds: Option<f64>, expected: f64) -> bool {
    seconds.is_some_and(|seconds| (seconds - expected).abs() < 3.0)
}

#[tokio::test]
async fn removing_an_override_never_fires_a_time_before_the_watermark() {
    let database = registered().await;
    let pool = &database.pool;
    latest_mark().await;
    let watermark = ago(60);
    due_only(pool, &["on_the_clock_every_ten_minutes"], watermark).await;
    turn_off(pool, "on_the_clock_every_ten_minutes", &[utc_date(watermark), utc_today()]).await;
    fire(pool).await;
    assert!(runs(pool, "on_the_clock_every_ten_minutes").await.is_empty());

    sqlx::query("DELETE FROM downbeat.schedule_override").execute(pool).await.unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = 'on_the_clock_every_ten_minutes'",
    )
    .execute(pool)
    .await
    .unwrap();
    fire(pool).await;
    assert!(runs(pool, "on_the_clock_every_ten_minutes").await.is_empty(), "the times passed while off stay passed");
}

// When a `daily_at` occurrence expires is a unit test of `CompiledSchedule::expiry`.

#[tokio::test]
async fn only_the_latest_missed_occurrence_creates_a_run_and_the_earlier_ones_are_reported_dropped() {
    let database = registered().await;
    let pool = &database.pool;
    let latest = latest_mark().await;
    // Every ten minutes: 50, 40, 30, 20 and 10 minutes before the latest mark, and the mark.
    due_only(pool, &["on_the_clock_every_ten_minutes"], latest - SignedDuration::from_mins(55)).await;
    fire(pool).await;

    assert_eq!(
        runs(pool, "on_the_clock_every_ten_minutes").await,
        [(latest, Some(latest + SignedDuration::from_mins(10)))]
    );
    let dropped = events(pool, "on_the_clock_every_ten_minutes", "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0]["count"], 5);
    assert_eq!(instant(&dropped[0]["first"]), latest - SignedDuration::from_mins(50));
    assert_eq!(instant(&dropped[0]["last"]), latest - SignedDuration::from_mins(10));
    assert_eq!(dropped[0]["quiet"], true, "missing an `every` schedule's occurrences is routine");
}

// Today is off, so the latest missed occurrence is yesterday's last, which expired at
// midnight, one interval later.
#[tokio::test]
async fn an_expired_latest_occurrence_creates_no_run_and_is_reported_with_the_dropped_ones() {
    let database = registered().await;
    let pool = &database.pool;
    let today = utc_today();
    let midnight = utc_midnight(today);
    // Yesterday's 23:10 to 23:50 are missed; today and tomorrow are off, in case midnight passes.
    turn_off(pool, "on_the_clock_missed_and_expired", &[today, today.tomorrow().unwrap()]).await;
    due_only(pool, &["on_the_clock_missed_and_expired"], midnight - SignedDuration::from_mins(55)).await;
    fire(pool).await;

    assert!(runs(pool, "on_the_clock_missed_and_expired").await.is_empty(), "yesterday's last expired at midnight");
    let dropped = events(pool, "on_the_clock_missed_and_expired", "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0]["count"], 5);
    assert_eq!(instant(&dropped[0]["first"]), midnight - SignedDuration::from_mins(50));
    assert_eq!(instant(&dropped[0]["last"]), midnight - SignedDuration::from_mins(10));
}

#[tokio::test]
async fn a_paused_schedule_creates_no_run_and_its_watermark_still_moves_to_now() {
    let database = registered().await;
    let pool = &database.pool;
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('schedule', 'on_the_clock_every_ten_minutes', 'test', 'held')",
    )
    .execute(pool)
    .await
    .unwrap();
    due_only(pool, &["on_the_clock_every_ten_minutes"], ago(60)).await;
    fire(pool).await;

    assert!(runs(pool, "on_the_clock_every_ten_minutes").await.is_empty());
    assert!(events(pool, "on_the_clock_every_ten_minutes", "occurrences_dropped").await.is_empty());
    assert!(close_to(seconds_from_now(pool, "on_the_clock_every_ten_minutes", "watermark").await, 0.0));
}

#[tokio::test]
async fn after_firing_the_watermark_is_now_and_next_due_at_is_the_next_occurrence() {
    let database = registered().await;
    let pool = &database.pool;
    let latest = latest_mark().await;
    due_only(pool, &["on_the_clock_every_ten_minutes", "never_on_the_clock_never_fires"], ago(60)).await;
    let before = Timestamp::now();
    fire(pool).await;
    let after = Timestamp::now();

    let (watermark, next_due_at) = state(pool, "on_the_clock_every_ten_minutes").await;
    assert!(watermark >= before - SignedDuration::from_secs(1) && watermark <= after, "{watermark}");
    assert_eq!(next_due_at, Some(latest + SignedDuration::from_mins(10)));
    let (_, never) = state(pool, "never_on_the_clock_never_fires").await;
    assert!(never.is_some(), "an active schedule with no occurrence in 370 days schedules a daily recheck");
}

// Both when firing and when registering.
#[tokio::test]
async fn the_watermark_never_moves_backwards() {
    let database = registered().await;
    let pool = &database.pool;
    let ahead = ago(-60);
    due_only(pool, &["never_on_the_clock_never_fires"], ahead).await;
    fire(pool).await;
    assert_eq!(state(pool, "never_on_the_clock_never_fires").await.0, ahead, "firing");

    sqlx::query(
        "UPDATE downbeat.schedule_state SET times_hash = 'an older hash', last_registered_at = now() - interval '1 hour'
          WHERE schedule = 'never_on_the_clock_never_fires'",
    )
    .execute(pool)
    .await
    .unwrap();
    register(pool).await;
    assert_eq!(state(pool, "never_on_the_clock_never_fires").await.0, ahead, "registering a stale, changed schedule");
}

// Both a schedule's rule and a dates rule may panic.
#[tokio::test]
async fn a_panicking_schedule_rule_or_dates_rule_costs_only_its_own_schedule() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(60);
    due_only(
        pool,
        &["on_the_clock_rule_panics", "on_a_panicking_rule_dates_rule_panics", "on_the_clock_every_ten_minutes"],
        watermark,
    )
    .await;
    fire(pool).await;

    assert_eq!(runs(pool, "on_the_clock_every_ten_minutes").await.len(), 1, "the other schedule still fires");
    for schedule in ["on_the_clock_rule_panics", "on_a_panicking_rule_dates_rule_panics"] {
        assert!(runs(pool, schedule).await.is_empty(), "{schedule}");
        let failed = events(pool, schedule, "schedule_failed").await;
        assert_eq!(failed.len(), 1, "{schedule}: {failed:?}");
        assert!(failed[0]["error"].as_str().unwrap().contains("panicked"), "{schedule}: {failed:?}");
        assert!(close_to(seconds_from_now(pool, schedule, "next_due_at").await, 60.0), "{schedule}");
        assert_eq!(state(pool, schedule).await.0, watermark, "{schedule}: the failed firing is rolled back");
    }
}

#[tokio::test]
async fn one_poll_fires_every_due_schedule_a_batch_of_fifty_at_a_time() {
    let database = registered().await;
    let pool = &database.pool;
    let crowd: Vec<String> = (0..CROWD).map(|index| format!("never_on_the_clock_crowd_{index:02}")).collect();
    let names: Vec<&str> = crowd.iter().map(String::as_str).collect();
    due_only(pool, &names, ago(1)).await;
    let still_due = || async {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM downbeat.schedule_state WHERE next_due_at IS NOT NULL AND next_due_at <= now()",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        count
    };
    // More are due than one batch of 50 holds; the next batch runs at once.
    assert_eq!(still_due().await, i64::try_from(CROWD).unwrap());
    fire(pool).await;
    assert_eq!(still_due().await, 0);
}

#[tokio::test]
async fn a_new_schedule_starts_with_its_watermark_and_next_due_at_at_now() {
    let database = registered().await;
    let pool = &database.pool;
    assert!(close_to(seconds_from_now(pool, "never_on_the_clock_never_fires", "watermark").await, 0.0));
    assert!(close_to(seconds_from_now(pool, "never_on_the_clock_never_fires", "next_due_at").await, 0.0));
}

#[tokio::test]
async fn a_schedule_registered_more_than_ten_minutes_ago_starts_again_from_now() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(60);
    for (schedule, seen) in
        [("never_on_the_clock_never_fires", "11 minutes"), ("never_on_the_clock_all_day_every", "9 minutes")]
    {
        sqlx::query(
            "UPDATE downbeat.schedule_state SET watermark = $2, next_due_at = NULL, last_registered_at = now() - $3::interval
              WHERE schedule = $1",
        )
        .bind(schedule)
        .bind(watermark.to_sqlx())
        .bind(seen)
        .execute(pool)
        .await
        .unwrap();
    }
    register(pool).await;
    assert!(close_to(seconds_from_now(pool, "never_on_the_clock_never_fires", "watermark").await, 0.0), "stale");
    assert_eq!(state(pool, "never_on_the_clock_all_day_every").await.0, watermark, "seen nine minutes ago");
}

#[tokio::test]
async fn a_schedule_whose_times_changed_starts_five_seconds_before_now_and_is_due_at_once() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(60);
    sqlx::query("UPDATE downbeat.schedule_state SET watermark = $1, next_due_at = NULL WHERE schedule = ANY($2)")
        .bind(watermark.to_sqlx())
        .bind(["never_on_the_clock_never_fires", "never_on_the_clock_all_day_every"])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET times_hash = 'an older hash' WHERE schedule = 'never_on_the_clock_never_fires'")
        .execute(pool)
        .await
        .unwrap();
    register(pool).await;

    assert!(close_to(seconds_from_now(pool, "never_on_the_clock_never_fires", "watermark").await, -5.0), "changed");
    assert!(close_to(seconds_from_now(pool, "never_on_the_clock_never_fires", "next_due_at").await, 0.0), "changed");
    assert_eq!(state(pool, "never_on_the_clock_all_day_every").await.0, watermark, "unchanged times keep watermark");
    assert!(
        close_to(seconds_from_now(pool, "never_on_the_clock_all_day_every", "next_due_at").await, 0.0),
        "startup registration revives null next_due_at"
    );
}

#[tokio::test]
async fn a_firing_pass_ends_even_when_firing_takes_longer_than_the_schedules_interval() {
    use std::sync::atomic::Ordering;
    // Firing 60 schedules takes about 1.8 s, longer than their one-second interval, so the first
    // ones fired are due again before the pass reaches the last.
    downbeat_e2e::measured::SLOW_SCHEDULES.store(60, Ordering::Relaxed);
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, definition_for(ScheduleGroup::Measured)).await.unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET watermark = now() - interval '2 seconds', next_due_at = now() - interval '1 second'
          WHERE schedule LIKE 'on_slow_schedules_slow_every_second_%'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let pass = measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Measured));
    tokio::time::timeout(std::time::Duration::from_secs(30), pass).await.expect("one firing pass ends").unwrap();
    let fired: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT schedule) FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'on_slow_schedules'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(fired, 60, "every schedule due when the pass began fired");
}

// 8.7: firing skips a schedule row another transaction holds, rather than waiting for it.
#[tokio::test]
async fn a_schedule_locked_by_another_transaction_is_skipped_not_waited_on() {
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, definition_for(ScheduleGroup::Rules)).await.unwrap();
    for statement in [
        "UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'ticks_at_midnight'",
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '25 hours'
          WHERE schedule = 'ticks_at_midnight'",
    ] {
        sqlx::query(statement).execute(&database.pool).await.unwrap();
    }
    let state = async || -> (i64, Option<Timestamp>) {
        let (count, watermark): (i64, Option<jiff_sqlx::Timestamp>) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'ticks_at_midnight'),
                    (SELECT watermark FROM downbeat.schedule_state WHERE schedule = 'ticks_at_midnight')",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap();
        (count, watermark.map(jiff_sqlx::Timestamp::to_jiff))
    };
    let before = state().await;

    let mut holder = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.schedule_state WHERE schedule = 'ticks_at_midnight' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let fired = tokio::time::timeout(
        Duration::from_secs(5),
        measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Rules)),
    )
    .await;
    assert!(fired.is_ok(), "firing returned without waiting for the lock");
    fired.unwrap().unwrap();
    assert_eq!(state().await, before, "the locked schedule was left alone");

    holder.rollback().await.unwrap();
    measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Rules)).await.unwrap();
    assert_eq!(state().await.0, 1, "once free, the schedule fires");
}

/// This many seconds ago, to the whole second.
fn seconds_ago(seconds: i64) -> Timestamp {
    Timestamp::from_second(Timestamp::now().as_second() - seconds).unwrap()
}

// 8.8: of the earlier occurrences, only those more than ten seconds old are reported dropped.
#[tokio::test]
async fn missed_occurrences_under_ten_seconds_old_are_not_reported_dropped() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'on_the_clock_every_second'")
        .execute(pool)
        .await
        .unwrap();
    let watermark = seconds_ago(40);
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $1 WHERE schedule = 'on_the_clock_every_second'",
    )
    .bind(watermark.to_sqlx())
    .execute(pool)
    .await
    .unwrap();
    measure::fire_due_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();

    let due: Vec<jiff_sqlx::Timestamp> = sqlx::query_scalar(
        "SELECT due_at FROM downbeat.run WHERE finished_at IS NULL AND schedule = 'on_the_clock_every_second'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(due.len(), 1, "only the latest occurrence creates a run: {due:?}");
    let latest = due[0].to_jiff();
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit
          WHERE action = 'event' AND schedule = 'on_the_clock_every_second' AND detail->>'event' = 'occurrences_dropped'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    let first: Timestamp = events[0]["first"].as_str().unwrap().parse().unwrap();
    let last: Timestamp = events[0]["last"].as_str().unwrap().parse().unwrap();
    assert_eq!(first, watermark + SignedDuration::from_secs(1));
    // The occurrences of the last ten seconds before firing are dropped but not reported.
    let unreported = latest.duration_since(last).as_secs();
    assert!((10..=12).contains(&unreported), "{last} is {unreported} s before the latest, {latest}: {}", events[0]);
    assert_eq!(events[0]["count"], last.duration_since(first).as_secs() + 1, "{}", events[0]);
}

#[tokio::test]
async fn an_off_task_sets_next_due_at_to_null_and_calls_no_rules() {
    let database = registered().await;
    let pool = &database.pool;
    // `switched_off_daily` is on `switched_off` (`.off_if(true, ...)`), whose `.dates` and `.on`
    // rules panic if called.
    due_only(pool, &["switched_off_daily"], ago(60 * 48)).await;
    fire(pool).await;

    assert!(runs(pool, "switched_off_daily").await.is_empty());
    assert!(events(pool, "switched_off_daily", "schedule_failed").await.is_empty());
    assert!(events(pool, "switched_off_daily", "occurrences_dropped").await.is_empty());
    assert_eq!(state(pool, "switched_off_daily").await.1, None, "off task stops waking");

    // Re-registering while off also advances `watermark` to `now()`, so re-enabling the task in
    // a later deploy never fires stale occurrences from the disabled period.
    let stale_watermark = ago(60 * 48);
    sqlx::query("UPDATE downbeat.schedule_state SET watermark = $1 WHERE schedule = 'switched_off_daily'")
        .bind(stale_watermark.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    register(pool).await;
    assert!(
        close_to(seconds_from_now(pool, "switched_off_daily", "watermark").await, 0.0),
        "register advances watermark for off tasks"
    );
    assert_eq!(state(pool, "switched_off_daily").await.1, None);
}

#[tokio::test]
async fn a_full_outage_over_ten_minutes_catches_up_and_drops_occurrences() {
    let database = registered().await;
    let pool = &database.pool;
    let latest = latest_mark().await;
    let watermark = latest - SignedDuration::from_mins(35);
    // Every schedule in schedule_state stopped registering 30 minutes ago (a full server/DB outage).
    sqlx::query(
        "UPDATE downbeat.schedule_state
            SET watermark = $1, next_due_at = NULL, last_registered_at = now() - interval '30 minutes'",
    )
    .bind(watermark.to_sqlx())
    .execute(pool)
    .await
    .unwrap();

    register(pool).await;
    assert_eq!(state(pool, "on_the_clock_every_ten_minutes").await.0, watermark, "full outage preserves watermark");
    assert!(
        close_to(seconds_from_now(pool, "on_the_clock_every_ten_minutes", "next_due_at").await, 0.0),
        "startup registration wakes stale next_due_at"
    );

    due_only(pool, &["on_the_clock_every_ten_minutes"], watermark).await;
    fire(pool).await;
    assert_eq!(
        runs(pool, "on_the_clock_every_ten_minutes").await,
        [(latest, Some(latest + SignedDuration::from_mins(10)))]
    );
    let dropped = events(pool, "on_the_clock_every_ten_minutes", "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0]["count"], 3);
}

#[tokio::test]
async fn a_full_outage_over_seven_days_resets_watermark() {
    let database = registered().await;
    let pool = &database.pool;
    let old_watermark = ago(60 * 24 * 9);
    sqlx::query(
        "UPDATE downbeat.schedule_state
            SET watermark = $1, last_registered_at = now() - interval '8 days'",
    )
    .bind(old_watermark.to_sqlx())
    .execute(pool)
    .await
    .unwrap();

    register(pool).await;
    assert!(
        close_to(seconds_from_now(pool, "on_the_clock_every_ten_minutes", "watermark").await, 0.0),
        "outage past 7-day cap resets watermark to now"
    );
}

#[tokio::test]
async fn a_dormant_schedule_beyond_lookahead_schedules_recheck_instead_of_null() {
    let database = registered().await;
    let pool = &database.pool;
    due_only(pool, &["never_on_the_clock_never_fires"], ago(60)).await;
    fire(pool).await;
    let recheck = seconds_from_now(pool, "never_on_the_clock_never_fires", "next_due_at").await;
    assert!(
        recheck.is_some_and(|seconds| (seconds - 86_400.0).abs() < 30.0),
        "active schedule with no date in 370 days rechecks in 24h, got {recheck:?}"
    );
}

#[tokio::test]
async fn a_new_build_refreshes_stale_next_due_at_without_moving_watermark() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(30);
    let far_future = ago(-60 * 24 * 30);
    sqlx::query(
        "UPDATE downbeat.schedule_state
            SET watermark = $1, next_due_at = $2, planned_build = 'build-v1'
          WHERE schedule = 'on_the_clock_every_ten_minutes'",
    )
    .bind(watermark.to_sqlx())
    .bind(far_future.to_sqlx())
    .execute(pool)
    .await
    .unwrap();

    // Same build on a 60-second heartbeat (`refresh_due = false`) preserves the planned `next_due_at`.
    measure::register_schedules_as_build(pool, firing(), "build-v1", false).await.unwrap();
    assert_eq!(state(pool, "on_the_clock_every_ten_minutes").await, (watermark, Some(far_future)));

    // A newer build on a 60-second heartbeat wakes stale future `next_due_at` without moving watermark.
    measure::register_schedules_as_build(pool, firing(), "build-v2", false).await.unwrap();
    assert_eq!(
        state(pool, "on_the_clock_every_ten_minutes").await.0,
        watermark,
        "watermark preserved across build change"
    );
    assert!(
        close_to(seconds_from_now(pool, "on_the_clock_every_ten_minutes", "next_due_at").await, 0.0),
        "build change pulls stale next_due_at to now"
    );
}
