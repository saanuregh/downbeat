//! Schedule rules: a date the `.on` rule is false for leaves no run
//! and shows on the calendar; a special day fires at its own times under the schedule's name, and
//! shows on the calendar once for each; catching up passes over skips; only occurrences the rule
//! would run are reported dropped. Firing is driven one
//! engine step at a time with the `Firing` schedule group; the tests read stored facts, never the
//! wall clock, since the midnights they fire may be any day's.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{Done, OverrideRequest};
use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::scheduling_tasks::is_odd_day;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use support::rpc::{local_rpc, local_rpc_in, refusal_message};
use support::{utc_at, utc_date, utc_midnight};

use crate::support::schedules::{ago, due_only, events, fire, instant, registered, turn_off};

/// The occurrences a schedule fired, oldest first: each created a run, or joined one with the same
/// work (`takes_a_day_odd_days` and `takes_a_day_even_days` start the same task with the same input).
async fn due_times(pool: &PgPool, schedule: &str) -> Vec<Timestamp> {
    let rows: Vec<jiff_sqlx::Timestamp> = sqlx::query_scalar(
        "SELECT due_at FROM downbeat.run WHERE finished_at IS NULL AND schedule = $1
         UNION ALL SELECT due_at FROM downbeat.occurrence_without_run WHERE schedule = $1
         ORDER BY due_at",
    )
    .bind(schedule)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter().map(jiff_sqlx::Timestamp::to_jiff).collect()
}

/// Whether `takes_a_day_odd_days` (`odd`) or `takes_a_day_even_days` runs on `date`.
fn runs_on(odd: bool, date: Date) -> bool {
    is_odd_day(date) == odd
}

/// The schedule that runs on odd dates, or on even ones.
fn parity_schedule(odd: bool) -> &'static str {
    if odd { "takes_a_day_odd_days" } else { "takes_a_day_even_days" }
}

#[tokio::test]
async fn a_rule_s_skip_creates_no_run_and_reports_nothing_dropped() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    due_only(pool, &["never_on_the_clock_rule_always_skips"], ago(3 * 24 * 60)).await;
    fire(pool, ScheduleGroup::Firing).await;

    assert!(due_times(pool, "never_on_the_clock_rule_always_skips").await.is_empty());
    assert!(events(pool, "never_on_the_clock_rule_always_skips", "occurrences_dropped").await.is_empty());
    let moved: bool = sqlx::query_scalar(
        "SELECT watermark > now() - interval '1 minute' FROM downbeat.schedule_state WHERE schedule = $1",
    )
    .bind("never_on_the_clock_rule_always_skips")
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
    let calendar = rpc.call(methods::CalendarGet { date: Some(day) }).await;

    let off = calendar
        .days_off
        .iter()
        .find(|off| off.schedule == "never_on_the_clock_rule_always_skips")
        .expect("the day is off");
    assert_eq!(off.reason, "2030-01-07 is not one of never_its_day");
    assert!(
        calendar.entries.iter().all(|entry| entry.schedule != "never_on_the_clock_rule_always_skips"),
        "no occurrence is listed"
    );
}

// Catching up walks the missed occurrences newest first and passes over each skip.
#[tokio::test]
async fn catching_up_passes_over_a_skipped_latest_occurrence_and_runs_the_one_before() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    // At least the last two midnights are missed; each schedule skips one of them.
    due_only(pool, &["takes_a_day_odd_days", "takes_a_day_even_days"], ago(50 * 60)).await;
    fire(pool, ScheduleGroup::Firing).await;

    let mut ran = Vec::new();
    for odd in [true, false] {
        let schedule = parity_schedule(odd);
        let due = due_times(pool, schedule).await;
        assert_eq!(due.len(), 1, "{schedule}: only one occurrence runs: {due:?}");
        assert_eq!(TimeZone::UTC.to_datetime(due[0]).time(), Time::MIN, "{schedule} fires at midnight");
        assert!(runs_on(odd, utc_date(due[0])), "{schedule} ran {} on a date its rule skips", due[0]);
        ran.push(due[0]);
    }
    // The two ran on consecutive midnights, so one of them passed over the latest, which it skips.
    let (newest, other) = (ran[0].max(ran[1]), ran[0].min(ran[1]));
    assert_eq!(newest.duration_since(other), SignedDuration::from_hours(24), "{ran:?}");
}

// Only occurrences the rule would have run are reported dropped.
#[tokio::test]
async fn the_dropped_count_leaves_out_the_occurrences_the_rule_skips() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    let watermark = ago(6 * 24 * 60 + 30);
    due_only(pool, &["takes_a_day_odd_days", "takes_a_day_even_days"], watermark).await;
    fire(pool, ScheduleGroup::Firing).await;

    for odd in [true, false] {
        assert_ran_only_on_its_days(pool, parity_schedule(odd), odd, watermark).await;
    }
}

/// That `schedule`, a midnight schedule fired once since `watermark` more than a few days ago, ran
/// at a midnight of its days (odd ones when `odd`), and dropped only the missed midnights of its
/// days before it.
async fn assert_ran_only_on_its_days(pool: &PgPool, schedule: &str, odd: bool, watermark: Timestamp) {
    let due = due_times(pool, schedule).await;
    assert_eq!(due.len(), 1, "{schedule}: only one occurrence runs: {due:?}");
    let ran = due[0];
    let ran_date = utc_date(ran);
    assert!(runs_on(odd, ran_date), "{schedule} ran {ran} on a date it makes no run");
    // Every midnight after the watermark and before the one that ran.
    let missed: Vec<Date> =
        std::iter::successors(Some(utc_date(watermark).tomorrow().unwrap()), |day| day.tomorrow().ok())
            .take_while(|date| *date < ran_date)
            .collect();
    let would_run: Vec<Date> = missed.iter().copied().filter(|date| runs_on(odd, *date)).collect();
    assert!(would_run.len() < missed.len(), "{schedule}: some missed midnights are skipped: {missed:?}");
    let dropped = events(pool, schedule, "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{schedule}: {dropped:?}");
    assert_eq!(dropped[0]["count"], would_run.len(), "{schedule}: {}", dropped[0]);
    assert_eq!(dropped[0]["at_least"], false, "{schedule}: {}", dropped[0]);
    assert_eq!(instant(&dropped[0]["first"]), utc_midnight(would_run[0]), "{schedule}");
    assert_eq!(instant(&dropped[0]["last"]), utc_midnight(*would_run.last().unwrap()), "{schedule}");
}

/// Fires at midnight, and on odd days at 00:30 instead.
const LATER_ON_ODD_DAYS: &str = "later_on_odd_days";

// Catching up across normal and special days runs the newest missed time, whichever kind of day
// it is on, and reports every older one dropped.
#[tokio::test]
async fn a_special_day_fires_at_its_special_time() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    let watermark = ago(6 * 24 * 60 + 30);
    due_only(pool, &[LATER_ON_ODD_DAYS], watermark).await;
    fire(pool, ScheduleGroup::Firing).await;

    let due = due_times(pool, LATER_ON_ODD_DAYS).await;
    assert_eq!(due.len(), 1, "only one occurrence runs: {due:?}");
    let time_on = |date: Date| if is_odd_day(date) { Time::constant(0, 30, 0, 0) } else { Time::MIN };
    let ran = TimeZone::UTC.to_datetime(due[0]);
    assert_eq!(ran.time(), time_on(ran.date()), "{ran} fires at its date's own time");
    let missed = std::iter::successors(Some(utc_date(watermark)), |day| day.tomorrow().ok())
        .take_while(|date| *date < ran.date())
        .filter(|date| utc_at(*date, time_on(*date)) > watermark)
        .count();
    let dropped = events(pool, LATER_ON_ODD_DAYS, "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0]["count"], missed, "one time a day: {}", dropped[0]);
}

#[tokio::test]
async fn a_dated_override_turns_a_special_day_off() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    let watermark = ago(6 * 24 * 60 + 30);
    let dates: Vec<Date> =
        std::iter::successors(Some(utc_date(watermark)), |day| day.tomorrow().ok()).take(8).collect();
    let odd: Vec<Date> = dates.into_iter().filter(|date| is_odd_day(*date)).collect();
    turn_off(pool, LATER_ON_ODD_DAYS, &odd).await;
    due_only(pool, &[LATER_ON_ODD_DAYS], watermark).await;
    fire(pool, ScheduleGroup::Firing).await;

    assert_ran_only_on_its_days(pool, LATER_ON_ODD_DAYS, false, watermark).await;
}

#[tokio::test]
async fn a_special_day_has_one_calendar_entry() {
    let database = support::Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let day = downbeat::date!("2030-01-31");
    let calendar = rpc.call(methods::CalendarGet { date: Some(day) }).await;

    let entries: Vec<Timestamp> =
        calendar.entries.iter().filter(|entry| entry.schedule == "special_on_the_31st").map(|entry| entry.at).collect();
    assert_eq!(entries, [utc_midnight(day) + SignedDuration::from_hours(4)], "04:00 instead of 03:00");
    assert!(calendar.days_off.iter().all(|off| off.schedule != "special_on_the_31st"), "{:?}", calendar.days_off);
}

/// Saves overrides of `gone_weekly`, a schedule no test definition has, one for each day from
/// tomorrow; returns their ids in date order.
async fn overrides_of_a_removed_schedule(pool: &PgPool, days: i32) -> Vec<i64> {
    sqlx::query_scalar(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         SELECT 'gone_weekly', CURRENT_DATE + day, 'n', 'test' FROM generate_series(1, $1) AS day
         RETURNING override_id",
    )
    .bind(days)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_override_on_a_removed_schedule_can_be_removed() {
    let database = support::Database::fresh().await;
    let ids = overrides_of_a_removed_schedule(&database.pool, 1).await;
    let rpc = local_rpc(&database).await;

    let request = OverrideRequest::new(["gone_weekly"], downbeat::date!("2030-01-07"), "holiday");
    let refused = rpc.refused(methods::OverridesAdd { request }).await;
    assert_eq!(refusal_message(&refused), "there is no schedule named gone_weekly");

    let _: Done = rpc.call(methods::OverridesRemove { id: ids[0] }).await;
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(left, 0);
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.audit WHERE action = 'remove_override' AND schedule = 'gone_weekly'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(audited, 1);

    let again = rpc.refused(methods::OverridesRemove { id: ids[0] }).await;
    assert_eq!(refusal_message(&again), format!("there is no override {}", ids[0]));
}

#[tokio::test]
async fn the_start_warning_prints_each_unknown_overrides_id() {
    let database = support::Database::fresh().await;
    let ids = overrides_of_a_removed_schedule(&database.pool, 2).await;

    let server = support::App::logging(&database, &["server"], ScheduleGroup::Base);
    server.wait_until_logged("server started").await;
    server
        .wait_until_logged(&format!(
            "the database holds an override of schedule gone_weekly (id {}), an override of schedule gone_weekly \
             (id {}), which name",
            ids[0], ids[1]
        ))
        .await;
    server.stop();
}
