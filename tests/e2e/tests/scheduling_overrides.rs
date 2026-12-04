//! Dated overrides and backfills through the RPC (spec section 8, rules 4, 16, 17 and 19),
//! with the test app running in the `rules` environment.

use crate::support;

use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use downbeat::rpc::types::{
    BackfillRequest, BackfillView, CalendarDay, CalendarSource, Done, ErrorCode, OverrideChange, OverrideRequest,
    OverrideView, Page,
};
use downbeat::rpc::{Code, Request};
use support::rpc::{Rpc, local_rpc_in, refusal};
use support::{Database, SOON, eventually};

/// Saves an override; answers its new ids.
async fn add_override(rpc: &Rpc, request: &OverrideRequest) -> Vec<i64> {
    rpc.call::<Done>(Request::OverridesAdd { request: request.clone(), preview: false }).await.ids
}

/// A page of overrides, of one date or all.
async fn overrides(
    rpc: &Rpc,
    date: Option<NaiveDate>,
    limit: Option<i64>,
    cursor: Option<String>,
) -> Page<OverrideView> {
    rpc.call(Request::OverridesList { date, limit, cursor }).await
}

/// A page of backfills, of one job or all.
fn backfills_call(job: Option<&str>, limit: Option<i64>, cursor: Option<String>) -> Request {
    Request::BackfillsList { job: job.map(str::to_owned), limit, cursor }
}

async fn backfills(rpc: &Rpc, job: Option<&str>, limit: Option<i64>, cursor: Option<String>) -> Page<BackfillView> {
    rpc.call(backfills_call(job, limit, cursor)).await
}

/// Starts a backfill.
async fn start_backfill(rpc: &Rpc, request: BackfillRequest) {
    let _: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
}

fn request(schedule: &str, date: NaiveDate, note: &str) -> OverrideRequest {
    OverrideRequest::new([schedule], date, OverrideChange::Off, note)
}

fn date(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

/// The first 31st whose 09:00, the first time of `replaced_window`, is still to come.
fn next_31st_after(after: DateTime<Utc>) -> NaiveDate {
    after
        .date_naive()
        .iter_days()
        .find(|day| day.day() == 31 && day.and_hms_opt(9, 0, 0).unwrap().and_utc() > after)
        .unwrap()
}

// Rule 4.
#[tokio::test]
async fn an_off_override_lists_the_date_as_a_day_off() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let day = date("2030-01-31");
    let times = |calendar: &CalendarDay| -> Vec<(String, CalendarSource)> {
        calendar
            .entries
            .iter()
            .filter(|entry| entry.schedule == "replaced_window")
            .map(|entry| (entry.at.format("%H:%M").to_string(), entry.source))
            .collect()
    };
    let normal = rpc.call::<CalendarDay>(Request::CalendarGet { date: Some(day) }).await;
    let normal_source = |time: &str| (time.to_owned(), CalendarSource::Normal);
    assert_eq!(times(&normal), [normal_source("09:00"), normal_source("09:30"), normal_source("10:00")]);

    add_override(&rpc, &request("replaced_window", day, "exchange holiday")).await;
    let off = rpc.call::<CalendarDay>(Request::CalendarGet { date: Some(day) }).await;
    assert!(times(&off).is_empty(), "{:?}", off.entries);
    let reasons: Vec<_> =
        off.days_off.iter().filter(|row| row.schedule == "replaced_window").map(|row| row.reason.as_str()).collect();
    assert_eq!(reasons, ["exchange holiday (dated override)"]);
}

// Rule 16.
#[tokio::test]
async fn an_override_is_refused_without_a_note_or_a_schedule() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let day = date("2030-01-07");
    let refused =
        [request("never_fires", day, " "), OverrideRequest::new([] as [&str; 0], day, OverrideChange::Off, "n")];
    for refused in &refused {
        rpc.refused(Request::OverridesAdd { request: refused.clone(), preview: false }).await;
    }
    let saved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(saved, 0);

    add_override(&rpc, &request("never_fires", day, "a test")).await;
}

// Rule 16.
#[tokio::test]
async fn a_second_override_for_the_same_schedule_and_date_replaces_the_first() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let day = date("2030-01-07");
    add_override(&rpc, &request("never_fires", day, "first")).await;
    add_override(&rpc, &request("never_fires", day, "second")).await;

    let overrides = overrides(&rpc, None, None, None).await.items;
    let saved: Vec<_> = overrides.iter().filter(|row| row.schedule == "never_fires").collect();
    assert_eq!(saved.len(), 1, "{overrides:?}");
    assert_eq!((saved[0].change.as_str(), saved[0].note.as_str()), ("off", "second"));
    assert_eq!(saved[0].date, day);
}

// Rule 17. Each change puts the next time a day away first, so the test sees it worked out again.
#[tokio::test]
async fn saving_or_removing_an_override_works_out_the_next_time_at_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let pool = &database.pool;
    let next_due_is = |at: DateTime<Utc>| {
        format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.schedule_state
                             WHERE schedule = 'replaced_window' AND next_due_at = '{}'::timestamptz)",
            at.to_rfc3339()
        )
    };
    let first = next_31st_after(Utc::now());
    let first_time = first.and_hms_opt(9, 0, 0).unwrap().and_utc();
    eventually(pool, &next_due_is(first_time), SOON).await;
    let put_off = || async {
        sqlx::query(
            "UPDATE downbeat.schedule_state SET next_due_at = now() + interval '1 day' WHERE schedule = 'replaced_window'",
        )
        .execute(pool)
        .await
        .unwrap();
    };
    put_off().await;

    let saved = add_override(&rpc, &request("replaced_window", first, "a test")).await;
    let second_time = next_31st_after(first_time).and_hms_opt(9, 0, 0).unwrap().and_utc();
    eventually(pool, &next_due_is(second_time), Duration::from_secs(5)).await;

    put_off().await;
    assert_eq!(saved.len(), 1, "{saved:?}");
    let _: Done = rpc.call(Request::OverridesRemove { id: saved[0], preview: false }).await;
    eventually(pool, &next_due_is(first_time), Duration::from_secs(5)).await;
}

// Rule 19, and its counterpart when the backfill continues on failure.
#[tokio::test]
async fn a_backfill_fails_at_a_failed_date_unless_it_continues_on_failure() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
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
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE job_name = 'fails_on_its_day'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("Stopped at 2030-01-31")), "{reason:?}");
    assert_eq!(runs, 1, "no date after the failed one runs");
    let failed = &backfills(&rpc, None, None, None).await.items[0];
    assert_eq!(failed.reached, date("2030-01-31"), "the date it stopped at");

    start_backfill(&rpc, backfill(true)).await;
    eventually(pool, "SELECT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'done')", Duration::from_secs(30))
        .await;
    let days: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE job_name = 'fails_on_its_day'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(days, 3, "one failed run before, then both dates");
    let done = &backfills(&rpc, None, None, None).await.items[0];
    assert_eq!(done.reached, date("2030-03-31"), "the last date it ran");
}

#[tokio::test]
async fn the_calendar_lists_a_schedule_whose_day_rule_fails_as_off_and_shows_the_others() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let day = date("2030-01-31");
    // One failing day rule does not fail the calendar.
    let calendar: CalendarDay = rpc.call(Request::CalendarGet { date: Some(day) }).await;

    for failing in ["day_rule_panics", "day_rule_fails"] {
        let off = calendar.days_off.iter().find(|off| off.schedule == failing).expect(failing);
        assert!(off.reason.starts_with("Its day rule failed"), "{failing}: {}", off.reason);
    }
    assert!(calendar.entries.iter().any(|entry| entry.schedule == "replaced_window"), "other schedules still show");
}

#[tokio::test]
async fn overrides_of_unknown_schedules_do_not_crowd_out_the_list() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    sqlx::query(
        "INSERT INTO downbeat.schedule_override (schedule, date, change, note, created_by)
         SELECT 'removed_schedule', current_date + day, 'off', 'old', 'test' FROM generate_series(0, 499) AS day",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    add_override(&rpc, &request("never_fires", date("2030-01-07"), "a test")).await;

    let overrides = overrides(&rpc, None, None, None).await.items;
    let schedules: Vec<&str> = overrides.iter().map(|row| row.schedule.as_str()).collect();
    assert_eq!(schedules, ["never_fires"]);
}

#[tokio::test]
async fn a_job_filter_finds_its_backfills_behind_many_others() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    sqlx::query(
        "INSERT INTO downbeat.backfill (job_name, schedule, from_date, to_date, reached, state, created_by, created_at)
         SELECT job, 'never_fires', current_date, current_date, current_date, 'done', 'test', now() - make_interval(secs => n)
           FROM (SELECT 'on_the_clock' AS job, 1000 AS n
                 UNION ALL SELECT 'someone_else', n FROM generate_series(0, 199) AS n) AS rows",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let backfills = backfills(&rpc, Some("on_the_clock"), None, None).await.items;
    let jobs: Vec<&str> = backfills.iter().map(|row| row.job.as_str()).collect();
    assert_eq!(jobs, ["on_the_clock"]);
}

#[tokio::test]
async fn backfills_and_overrides_come_a_page_at_a_time() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    sqlx::query(
        "INSERT INTO downbeat.schedule_override (schedule, date, change, note, created_by) VALUES
           ('never_fires', '2030-01-09', 'off', 'n', 't'), ('never_fires', '2030-01-08', 'off', 'n', 't'),
           ('missed_window', '2030-01-08', 'off', 'n', 't'), ('never_fires', '2030-01-07', 'off', 'n', 't')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.backfill (job_name, schedule, from_date, to_date, reached, state, created_by)
         SELECT CASE WHEN n % 2 = 0 THEN 'on_the_clock' ELSE 'someone_else' END, 'never_fires',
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
        ("2030-01-07", "never_fires"),
        ("2030-01-08", "missed_window"),
        ("2030-01-08", "never_fires"),
        ("2030-01-09", "never_fires"),
    ];
    assert_eq!(listed, expected.map(|(date, schedule)| (date.to_owned(), schedule.to_owned())));
    assert_eq!(second.next_cursor, None);
    let date = chrono::NaiveDate::from_ymd_opt(2030, 1, 8).unwrap();
    let one_day = overrides(&rpc, Some(date), None, None).await;
    let schedules: Vec<&str> = one_day.items.iter().map(|row| row.schedule.as_str()).collect();
    assert_eq!(schedules, ["missed_window", "never_fires"]);

    let first = backfills(&rpc, None, two, None).await;
    let second = backfills(&rpc, None, two, Some(first.next_cursor.clone().unwrap())).await;
    let third = backfills(&rpc, None, two, Some(second.next_cursor.clone().unwrap())).await;
    let ids: Vec<i64> = [first.items, second.items, third.items].concat().iter().map(|row| row.backfill_id).collect();
    assert_eq!(ids, [5, 4, 3, 2, 1], "newest first");
    assert_eq!(third.next_cursor, None);
    let one_job = backfills(&rpc, Some("on_the_clock"), None, None).await;
    let ids: Vec<i64> = one_job.items.iter().map(|row| row.backfill_id).collect();
    assert_eq!(ids, [4, 2]);

    let refused = rpc.refused(backfills_call(None, None, Some("not-an-id".into()))).await;
    assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{refused}");
}

#[tokio::test]
async fn an_override_for_several_schedules_answers_every_id() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let both =
        OverrideRequest::new(["missed_window", "never_fires"], date("2030-01-07"), OverrideChange::Off, "two at once");

    let ids = add_override(&rpc, &both).await;

    let stored: Vec<i64> =
        sqlx::query_scalar("SELECT override_id FROM downbeat.schedule_override ORDER BY override_id")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(ids, stored, "one id per schedule, in the order saved");
    assert_eq!(ids.len(), 2);
}
