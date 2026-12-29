//! Dated overrides and backfills through the RPC, with the test app running with the `Rules` schedule group.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::rpc::types::{
    BackfillRequest, BackfillState, BackfillView, CalendarEntry, Done, ErrorCode, OverrideRequest, OverrideView, Page,
    PageRequest, ScheduleDayState,
};
use downbeat::rpc::{Code, methods};
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use support::rpc::{Rpc, local_rpc_in, refusal};
use support::schedules::{occurrences, schedule_days};
use support::{Database, SOON, date, eventually, utc_at, utc_date};

/// Saves an override; answers its new ids.
async fn add_override(rpc: &Rpc, request: &OverrideRequest) -> Vec<i64> {
    rpc.call(methods::OverridesAdd { request: request.clone() }).await.ids
}

/// A page of overrides, of one date or all.
async fn overrides(rpc: &Rpc, date: Option<Date>, limit: Option<u32>, cursor: Option<String>) -> Page<OverrideView> {
    rpc.call(methods::OverridesList { date, page: PageRequest { limit, cursor } }).await
}

/// A page of backfills, of one task or all.
fn backfills_call(task: Option<&str>, limit: Option<u32>, cursor: Option<String>) -> methods::BackfillsList {
    methods::BackfillsList { task: task.map(str::to_owned), page: PageRequest { limit, cursor } }
}

async fn backfills(rpc: &Rpc, task: Option<&str>, limit: Option<u32>, cursor: Option<String>) -> Page<BackfillView> {
    rpc.call(backfills_call(task, limit, cursor)).await
}

/// Starts a backfill.
async fn start_backfill(rpc: &Rpc, request: BackfillRequest) {
    let _: Done = rpc.call(methods::BackfillsStart { request }).await;
}

fn request(schedule: &str, date: Date, note: &str) -> OverrideRequest {
    OverrideRequest::new([schedule], date, note)
}

/// The first 31st whose 09:00, the first time of `on_the_31st_three_times_on_the_31st`, is still to come.
fn next_31st_after(after: Timestamp) -> Date {
    std::iter::successors(Some(utc_date(after)), |day| day.tomorrow().ok())
        .find(|day| day.day() == 31 && utc_at(*day, Time::new(9, 0, 0, 0).unwrap()) > after)
        .unwrap()
}

#[tokio::test]
async fn an_off_override_lists_the_date_as_a_day_off() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let day = date("2030-01-31");
    let times = |entries: &[CalendarEntry]| -> Vec<String> {
        entries
            .iter()
            .filter(|entry| entry.schedule == "on_the_31st_three_times_on_the_31st")
            .map(|entry| TimeZone::UTC.to_datetime(entry.at).strftime("%H:%M").to_string())
            .collect()
    };
    let normal = occurrences(&rpc, day, None).await;
    assert_eq!(times(&normal), ["09:00", "09:30", "10:00"]);

    add_override(&rpc, &request("on_the_31st_three_times_on_the_31st", day, "exchange holiday")).await;
    let off = occurrences(&rpc, day, None).await;
    assert!(times(&off).is_empty(), "{off:?}");
    let reasons: Vec<_> = schedule_days(&rpc, day, 200)
        .await
        .into_iter()
        .filter(|row| row.schedule == "on_the_31st_three_times_on_the_31st")
        .filter_map(|row| match row.day {
            ScheduleDayState::Off { reason } => Some(reason),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, ["exchange holiday (dated override)"]);
}

#[tokio::test]
async fn an_override_is_refused_without_a_note_or_a_schedule() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let day = date("2030-01-07");
    let refused =
        [request("never_on_the_clock_never_fires", day, " "), OverrideRequest::new([] as [&str; 0], day, "n")];
    for refused in &refused {
        rpc.refused(methods::OverridesAdd { request: refused.clone() }).await;
    }
    let saved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(saved, 0);

    add_override(&rpc, &request("never_on_the_clock_never_fires", day, "a test")).await;
}

#[tokio::test]
async fn a_second_override_for_the_same_schedule_and_date_replaces_the_first() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let day = date("2030-01-07");
    add_override(&rpc, &request("never_on_the_clock_never_fires", day, "first")).await;
    add_override(&rpc, &request("never_on_the_clock_never_fires", day, "second")).await;

    let overrides = overrides(&rpc, None, None, None).await.items;
    let saved: Vec<_> = overrides.iter().filter(|row| row.schedule == "never_on_the_clock_never_fires").collect();
    assert_eq!(saved.len(), 1, "{overrides:?}");
    assert_eq!(saved[0].note, "second");
    assert_eq!(saved[0].date, day);
}

// Each change puts the next time a day away first, so the test sees it worked out again.
#[tokio::test]
async fn saving_or_removing_an_override_works_out_the_next_time_at_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let pool = &database.pool;
    let next_due_is = |at: Timestamp| {
        format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.schedule_state
                             WHERE schedule = 'on_the_31st_three_times_on_the_31st' AND next_due_at = '{at}'::timestamptz)"
        )
    };
    let first = next_31st_after(Timestamp::now());
    let first_time = utc_at(first, Time::new(9, 0, 0, 0).unwrap());
    eventually(pool, &next_due_is(first_time), SOON).await;
    let put_off = || async {
        sqlx::query(
            "UPDATE downbeat.schedule_state SET next_due_at = now() + interval '1 day' WHERE schedule = 'on_the_31st_three_times_on_the_31st'",
        )
        .execute(pool)
        .await
        .unwrap();
    };
    put_off().await;

    let saved = add_override(&rpc, &request("on_the_31st_three_times_on_the_31st", first, "a test")).await;
    let second_time = utc_at(next_31st_after(first_time), Time::new(9, 0, 0, 0).unwrap());
    eventually(pool, &next_due_is(second_time), Duration::from_secs(5)).await;

    put_off().await;
    assert_eq!(saved.len(), 1, "{saved:?}");
    let _: Done = rpc.call(methods::OverridesRemove { id: saved[0] }).await;
    eventually(pool, &next_due_is(first_time), Duration::from_secs(5)).await;
}

// A failed date stops the backfill, unless it continues on failure, and then it ends failed too: not
// every date is done.
#[tokio::test]
async fn a_backfill_stops_at_a_failed_date_unless_it_continues_on_failure() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let pool = &database.pool;
    // The schedule fires on the 31st only: 2030-01-31 and 2030-03-31 in this range.
    let backfill = |continue_on_failure| {
        let request = BackfillRequest::new("fails_on_its_day", date("2030-01-31"), date("2030-03-31"));
        if continue_on_failure { request.continue_on_failure() } else { request }
    };
    start_backfill(&rpc, backfill(false)).await;
    eventually(pool, "SELECT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'failed')", SOON).await;
    let reason: Option<String> =
        sqlx::query_scalar("SELECT reason FROM downbeat.backfill").fetch_one(pool).await.unwrap();
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'fails_on_its_day'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("Stopped at 2030-01-31")), "{reason:?}");
    assert_eq!(runs, 1, "no date after the failed one runs");
    let failed = &backfills(&rpc, None, None, None).await.items[0];
    assert_eq!(failed.reached, date("2030-01-31"), "the date it stopped at");

    start_backfill(&rpc, backfill(true)).await;
    let ended = "SELECT NOT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'running')";
    eventually(pool, ended, Duration::from_secs(30)).await;
    let days: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'fails_on_its_day'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(days, 3, "one failed run before, then both dates");
    let went_on = &backfills(&rpc, None, None, None).await.items[0];
    assert_eq!(went_on.reached, date("2030-03-31"), "the last date it ran");
    assert_eq!(went_on.state, BackfillState::Failed);
    let reason = went_on.reason.as_deref().unwrap_or_default();
    assert!(
        reason.starts_with("2 of 2 dates are not done. The first is 2030-01-31: fails_on_its_day failed"),
        "{reason}"
    );
}

#[tokio::test]
async fn the_calendar_lists_a_schedule_whose_dates_rule_fails_as_off_and_shows_the_others() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let day = date("2030-01-31");
    // One failing dates rule does not fail the calendar.
    let days = schedule_days(&rpc, day, 200).await;

    let off = days
        .iter()
        .find(|off| off.schedule == "on_a_panicking_rule_dates_rule_panics")
        .expect("on_a_panicking_rule_dates_rule_panics");
    let ScheduleDayState::Off { reason } = &off.day else { panic!("{off:?}") };
    assert!(reason.starts_with("Its day could not be planned"), "{reason}");
    let others = occurrences(&rpc, day, None).await;
    assert!(
        others.iter().any(|entry| entry.schedule == "on_the_31st_three_times_on_the_31st"),
        "other schedules still show"
    );
}

#[tokio::test]
async fn overrides_of_unknown_schedules_do_not_crowd_out_the_list() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    sqlx::query(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         SELECT 'removed_schedule', current_date + day, 'old', 'test' FROM generate_series(0, 499) AS day",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    add_override(&rpc, &request("never_on_the_clock_never_fires", date("2030-01-07"), "a test")).await;

    let overrides = overrides(&rpc, None, None, None).await.items;
    let schedules: Vec<&str> = overrides.iter().map(|row| row.schedule.as_str()).collect();
    assert_eq!(schedules, ["never_on_the_clock_never_fires"]);
}

#[tokio::test]
async fn a_task_filter_finds_its_backfills_behind_many_others() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    sqlx::query(
        "INSERT INTO downbeat.backfill (task_name, schedule, from_date, to_date, reached, state, created_by, created_at)
         SELECT task, 'never_on_the_clock_never_fires', current_date, current_date, current_date, 'done', 'test', now() - make_interval(secs => n)
           FROM (SELECT 'on_the_clock' AS task, 1000 AS n
                 UNION ALL SELECT 'someone_else', n FROM generate_series(0, 199) AS n) AS rows",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let backfills = backfills(&rpc, Some("on_the_clock"), None, None).await.items;
    let tasks: Vec<&str> = backfills.iter().map(|row| row.task.as_str()).collect();
    assert_eq!(tasks, ["on_the_clock"]);
}

#[tokio::test]
async fn backfills_and_overrides_come_a_page_at_a_time() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    sqlx::query(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by) VALUES
           ('never_on_the_clock_never_fires', '2030-01-09', 'n', 't'), ('never_on_the_clock_never_fires', '2030-01-08', 'n', 't'),
           ('never_on_the_clock_missed_at_three', '2030-01-08', 'n', 't'), ('never_on_the_clock_never_fires', '2030-01-07', 'n', 't')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.backfill (task_name, schedule, from_date, to_date, reached, state, created_by)
         SELECT CASE WHEN n % 2 = 0 THEN 'on_the_clock' ELSE 'someone_else' END, 'never_on_the_clock_never_fires',
                current_date, current_date, current_date, 'done', 'test'
           FROM generate_series(1, 5) AS n ORDER BY n",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let two = Some(2);
    let first = overrides(&rpc, None, two, None).await;
    let second = overrides(&rpc, None, two, Some(first.next_cursor.clone().unwrap())).await;
    let listed: Vec<(String, String)> =
        [first.items, second.items].concat().into_iter().map(|row| (row.date.to_string(), row.schedule)).collect();
    let expected = [
        ("2030-01-07", "never_on_the_clock_never_fires"),
        ("2030-01-08", "never_on_the_clock_missed_at_three"),
        ("2030-01-08", "never_on_the_clock_never_fires"),
        ("2030-01-09", "never_on_the_clock_never_fires"),
    ];
    assert_eq!(listed, expected.map(|(date, schedule)| (date.to_owned(), schedule.to_owned())));
    assert_eq!(second.next_cursor, None);
    let date = downbeat::date!("2030-01-08");
    let one_day = overrides(&rpc, Some(date), None, None).await;
    let schedules: Vec<&str> = one_day.items.iter().map(|row| row.schedule.as_str()).collect();
    assert_eq!(schedules, ["never_on_the_clock_missed_at_three", "never_on_the_clock_never_fires"]);

    let first = backfills(&rpc, None, two, None).await;
    let second = backfills(&rpc, None, two, Some(first.next_cursor.clone().unwrap())).await;
    let third = backfills(&rpc, None, two, Some(second.next_cursor.clone().unwrap())).await;
    let ids: Vec<i64> = [first.items, second.items, third.items].concat().iter().map(|row| row.backfill_id).collect();
    assert_eq!(ids, [5, 4, 3, 2, 1], "newest first");
    assert_eq!(third.next_cursor, None);
    let one_task = backfills(&rpc, Some("on_the_clock"), None, None).await;
    let ids: Vec<i64> = one_task.items.iter().map(|row| row.backfill_id).collect();
    assert_eq!(ids, [4, 2]);

    let refused = rpc.refused(backfills_call(None, None, Some("not-an-id".into()))).await;
    assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{refused}");
}

#[tokio::test]
async fn an_override_for_several_schedules_answers_every_id() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let both = OverrideRequest::new(
        ["never_on_the_clock_missed_at_three", "never_on_the_clock_never_fires"],
        date("2030-01-07"),
        "two at once",
    );

    let ids = add_override(&rpc, &both).await;

    let stored: Vec<i64> =
        sqlx::query_scalar("SELECT override_id FROM downbeat.schedule_override ORDER BY override_id")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(ids, stored, "one id per schedule, in the order saved");
    assert_eq!(ids.len(), 2);

    // An unknown schedule among valid ones is refused before saving any override.
    let bad =
        OverrideRequest::new(["never_on_the_clock_never_fires", "no_such_schedule"], date("2030-01-08"), "should fail");
    let refused = rpc.refused(methods::OverridesAdd { request: bad }).await;
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::NotFound)), "{refused}");
    let for_next_day: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override WHERE date = DATE '2030-01-08'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(for_next_day, 0, "no override saved when any schedule is unknown");
}
