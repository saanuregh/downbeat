//! Schedules fire on time, two servers never fire the same occurrence twice, and the schedules
//! list and the calendar show each one's runs, next time and pause.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::scheduling_tasks::is_odd_day;
use std::time::Duration;

use downbeat::rpc::types::{
    CalendarEntry, ErrorCode, PageRequest, PauseKind, RunStatus, ScheduleDay, ScheduleDayState, ScheduleView,
};
use downbeat::rpc::{Code, methods};
use downbeat::testing::Schedules;
use jiff::Timestamp;
use jiff::civil::Time;
use serde_json::json;
use support::rpc::{local_rpc_in, local_rpc_without_worker, refusal};
use support::schedules::{
    assert_each_day_tallies_its_occurrences, occurrences, schedule_days, seed_occurrence, turn_off,
};
use support::{App, Database, SOON, eventually, utc_at, utc_date, utc_midnight};
use uuid::Uuid;

#[tokio::test]
async fn two_servers_fire_each_occurrence_once() {
    let database = Database::fresh().await;
    let _one =
        App::with_env(&database, &["server", "worker"], ScheduleGroup::Ticker, &[("DOWNBEAT_QUEUES", "default=2")]);
    let _two = App::with(&database, &["server"], ScheduleGroup::Ticker);

    eventually(
        &database.pool,
        "SELECT count(*) >= 4 FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'ticker' AND status = 'succeeded'",
        Duration::from_secs(20),
    )
    .await;
    let duplicates: i64 = sqlx::query_scalar(
        "SELECT count(*) - count(DISTINCT due_at) FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'ticker'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(duplicates, 0, "an occurrence fired twice");
}

/// A firing pass locks only its own definition's schedules. The Ticker definition leaves out more
/// due rows than one batch holds, so a pass that locked them too would lock the same batch for
/// ever; this one returns and leaves them as they were.
#[tokio::test]
async fn a_firing_pass_leaves_due_schedules_of_another_definition_alone() {
    let own = Schedules::of(downbeat_e2e::definition_for(ScheduleGroup::Ticker)).unwrap().names();
    let database = support::schedules::registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() - interval '1 minute'")
        .execute(pool)
        .await
        .unwrap();
    let others = "SELECT schedule, watermark::text, next_due_at::text FROM downbeat.schedule_state
                   WHERE schedule <> ALL($1) ORDER BY schedule";
    let before: Vec<(String, String, String)> = sqlx::query_as(others).bind(&own).fetch_all(pool).await.unwrap();
    assert!(before.len() > 50, "more rows the definition leaves out than one batch: {}", before.len());

    let pass = downbeat::measure::fire_due_schedules(pool, downbeat_e2e::definition_for(ScheduleGroup::Ticker));
    tokio::time::timeout(SOON, pass).await.expect("the pass returns").unwrap();

    let after: Vec<(String, String, String)> = sqlx::query_as(others).bind(&own).fetch_all(pool).await.unwrap();
    assert_eq!(after, before);
}

#[tokio::test]
async fn the_schedules_list_shows_the_definition_s_schedules_with_their_next_time_and_pause() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    rpc.pause_until_resumed(PauseKind::Schedule, "never_on_the_clock_never_fires", "not today").await;

    let schedules = rpc.call(methods::SchedulesList { task: None }).await;

    let names: Vec<&str> = schedules.iter().map(|schedule| schedule.name.as_str()).collect();
    assert!(names.is_sorted(), "by name: {names:?}");
    assert!(names.contains(&"never_on_the_clock_crowd_00"), "{names:?}");
    assert!(!names.contains(&"on_the_clock_every_second"), "only this definition's schedules: {names:?}");
    let view = |name: &str| schedules.iter().find(|schedule| schedule.name == name).unwrap();
    assert_eq!(
        view("never_on_the_clock_never_fires").paused.as_ref().map(|pause| pause.note.as_str()),
        Some("not today")
    );
    assert_eq!(view("never_on_the_clock_crowd_00").paused, None);
    assert_eq!(view("never_on_the_clock_crowd_00").task, "never_on_the_clock");
    assert_eq!(
        view("never_on_the_clock_never_fires").next_occurrence,
        None,
        "a schedule that never fires has no next time"
    );
}

#[tokio::test]
async fn the_schedules_list_keeps_one_task_s_schedules_when_asked() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let all = rpc.call(methods::SchedulesList { task: None }).await;

    let own: Vec<ScheduleView> = rpc.call(methods::SchedulesList { task: Some("never_on_the_clock".into()) }).await;

    let expected: Vec<&ScheduleView> = all.iter().filter(|schedule| schedule.task == "never_on_the_clock").collect();
    assert!(expected.len() > 1 && expected.len() < all.len(), "the product has other tasks' schedules too");
    let names = |views: &[&ScheduleView]| views.iter().map(|view| view.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&own.iter().collect::<Vec<_>>()), names(&expected));
    for (view, listed) in own.iter().zip(expected) {
        assert_eq!((&view.task, &view.times, &view.paused), (&listed.task, &listed.times, &listed.paused));
    }
    let unknown: Vec<ScheduleView> = rpc.call(methods::SchedulesList { task: Some("no_such_task".into()) }).await;
    assert!(unknown.is_empty(), "a task that is not in the definition has no schedules, as other task filters answer");
    let misspelt =
        json!({ "jsonrpc": "2.0", "id": 1, "method": "schedules.list", "params": { "tasks": "never_on_the_clock" } });
    let (_, answer) = rpc.post_as_caller(&misspelt.to_string()).await;
    assert_eq!(answer["error"]["code"], -32_602, "{answer}");
}

/// The first time of `on_the_31st_three_times_on_the_31st` after `after`: 09:00, 09:30 or 10:00 UTC on a 31st.
fn next_time_on_the_31st(after: Timestamp) -> Timestamp {
    std::iter::successors(Some(utc_date(after)), |day| day.tomorrow().ok())
        .filter(|day| day.day() == 31)
        .flat_map(|day| {
            [(9, 0), (9, 30), (10, 0)].map(|(hour, minute)| utc_at(day, Time::new(hour, minute, 0, 0).unwrap()))
        })
        .find(|time| *time > after)
        .unwrap()
}

/// The next occurrence the lists show is the schedule's own next time, from its times, its task's
/// dates rule and overrides, not when the server next looks at it: after a failed fire that is a minute
/// away, whatever the schedule's times.
#[tokio::test]
async fn the_next_occurrence_is_the_schedules_next_time_even_after_a_failed_fire() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let registered =
        "SELECT EXISTS (SELECT 1 FROM downbeat.schedule_state WHERE schedule = 'on_the_31st_three_times_on_the_31st')";
    eventually(&database.pool, registered, SOON).await;
    // What a failed fire leaves behind: the server tries again in a minute.
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now() + interval '1 minute' WHERE schedule = 'on_the_31st_three_times_on_the_31st'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let expected = next_time_on_the_31st(Timestamp::now());

    let schedules = rpc.call(methods::SchedulesList { task: None }).await;
    let task = rpc.call(methods::TasksGet { name: "on_the_31st".into() }).await;

    let view = |name: &str| schedules.iter().find(|schedule| schedule.name == name).unwrap();
    assert_eq!(view("on_the_31st_three_times_on_the_31st").next_occurrence, Some(expected));
    assert_eq!(
        view("on_a_panicking_rule_dates_rule_panics").next_occurrence,
        None,
        "a schedule whose dates rule fails has none"
    );
    assert_eq!(task.next_occurrence, Some(expected), "the soonest of the task's schedules");
}

/// The first 09:30 UTC on a 31st whose day number is odd after `after`.
fn next_half_past_nine_on_an_odd_31st(after: Timestamp) -> Timestamp {
    std::iter::successors(Some(utc_date(after)), |day| day.tomorrow().ok())
        .filter(|day| day.day() == 31 && is_odd_day(*day))
        .map(|day| utc_at(day, Time::new(9, 30, 0, 0).unwrap()))
        .find(|time| *time > after)
        .unwrap()
}

/// The next occurrence walks forward through the schedule's rule: `on_the_31st_odd_31sts` fires at 09:30 on
/// each 31st, and its rule skips the 31sts whose day number is even.
#[tokio::test]
async fn the_next_occurrence_passes_over_what_the_schedule_s_rule_skips() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let before = Timestamp::now();

    let schedules = rpc.call(methods::SchedulesList { task: Some("on_the_31st".into()) }).await;

    let next = schedules.iter().find(|schedule| schedule.name == "on_the_31st_odd_31sts").unwrap().next_occurrence;
    assert_eq!(next, Some(next_half_past_nine_on_an_odd_31st(before)));
    let rule_always_skips = rpc.call(methods::SchedulesList { task: None }).await;
    let skipped =
        rule_always_skips.iter().find(|schedule| schedule.name == "never_on_the_clock_rule_always_skips").unwrap();
    assert_eq!(skipped.next_occurrence, None, "a rule that skips every occurrence has no next run");
}

#[tokio::test]
async fn the_calendar_shows_each_occurrences_finished_run_and_whether_its_schedule_is_paused() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Ticker).await;
    let finished = "SELECT count(*) >= 2 FROM downbeat.run WHERE finished_at IS NOT NULL AND schedule = 'ticker' AND status = 'succeeded'";
    eventually(&database.pool, finished, support::SOON).await;
    rpc.pause_until_resumed(PauseKind::Schedule, "ticker", "enough").await;
    // A run a busy worker claims over a second late expires instead; those are not looked at.
    let runs: Vec<(Uuid, jiff_sqlx::Timestamp)> = sqlx::query_as(
        "SELECT run_id, due_at FROM downbeat.run WHERE finished_at IS NOT NULL AND schedule = 'ticker' AND status = 'succeeded' ORDER BY due_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    let runs: Vec<(Uuid, Timestamp)> = runs.into_iter().map(|(id, due_at)| (id, due_at.to_jiff())).collect();

    let date = utc_date(runs[0].1);
    let ticker = rpc
        .call(methods::CalendarOccurrences {
            date: Some(date),
            schedule: Some("ticker".into()),
            from: Some(runs[0].1),
            page: PageRequest::new().limit(200),
        })
        .await
        .items;

    // Runs after midnight belong to the next day's calendar.
    for (run_id, due_at) in runs.iter().filter(|(_, due_at)| utc_date(*due_at) == date) {
        let entry = ticker.iter().find(|entry| entry.at == *due_at).expect("the occurrence is on the calendar");
        let shown = entry.run.as_ref().expect("a finished occurrence shows its run");
        assert_eq!((shown.run_id, shown.status), (*run_id, RunStatus::Succeeded), "{entry:?}");
    }
    assert!(ticker.iter().all(|entry| entry.schedule == "ticker" && entry.paused), "every occurrence shows the pause");
    let ids: Vec<Uuid> = runs.iter().map(|(run_id, _)| *run_id).collect();
    let mut elsewhere = Vec::new();
    for day in schedule_days(&rpc, date, 200).await {
        if day.schedule != "ticker" && matches!(day.day, ScheduleDayState::Runs { .. }) {
            elsewhere.extend(occurrences(&rpc, date, Some(&day.schedule)).await);
        }
    }
    assert!(
        elsewhere.iter().filter_map(|entry| entry.run.as_ref()).all(|run| !ids.contains(&run.run_id)),
        "another schedule's occurrences do not show ticker's runs"
    );
}

/// The calendar pages occurrences in time order, then by schedule name, and its cursors hold the
/// parameters they were made with; each schedule's day lists those that fire by first occurrence,
/// then those that are off, and counts what its occurrences became as they are listed.
#[tokio::test]
async fn the_calendar_pages_occurrences_and_counts_them_per_schedule() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Ticker).await;
    let finished = "SELECT count(*) >= 2 FROM downbeat.run WHERE finished_at IS NOT NULL AND schedule = 'ticker' AND status = 'succeeded'";
    eventually(&database.pool, finished, SOON).await;
    rpc.pause_until_resumed(PauseKind::Schedule, "ticker", "enough").await;
    let quiet = "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'ticker'
                                     AND (finished_at IS NULL OR created_at > now() - interval '2 seconds'))";
    eventually(&database.pool, quiet, SOON).await;
    let first_due: jiff_sqlx::Timestamp =
        sqlx::query_scalar("SELECT min(due_at) FROM downbeat.run WHERE schedule = 'ticker'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let date = utc_date(first_due.to_jiff());

    let from = utc_at(date, Time::new(8, 59, 59, 0).unwrap());
    let calendar = |schedule: Option<&str>, from: Option<Timestamp>, limit: u32, cursor: Option<String>| {
        methods::CalendarOccurrences {
            date: Some(date),
            schedule: schedule.map(str::to_owned),
            from,
            page: PageRequest { limit: Some(limit), cursor },
        }
    };
    let key = |entry: &CalendarEntry| (entry.at, entry.schedule.clone());
    let whole = rpc.call(calendar(None, Some(from), 200, None)).await;
    let mut walked = Vec::new();
    let mut cursor = None;
    for _ in 0..10 {
        let page = rpc.call(calendar(None, Some(from), 2, cursor)).await;
        assert_eq!(page.items.len(), 2, "{page:?}");
        walked.extend(page.items.iter().map(key));
        cursor = page.next_cursor;
    }
    let expected: Vec<_> = whole.items.iter().take(20).map(key).collect();
    assert_eq!(walked, expected, "pages of two walk the same list as one page");
    let nine = utc_at(date, Time::new(9, 0, 0, 0).unwrap());
    assert_eq!(
        expected[..3],
        [(from, "ticker".to_owned()), (nine, "report".to_owned()), (nine, "ticker".to_owned())],
        "from is inclusive, and occurrences at one time follow their schedules' names"
    );

    let one = rpc.call(calendar(Some("ticker"), None, 1, None)).await;
    let ticker_cursor = one.next_cursor.expect("ticker fires all day");
    let mut other_date = calendar(Some("ticker"), None, 1, Some(ticker_cursor.clone()));
    other_date.date = date.tomorrow().ok();
    for (refused, why) in [
        (calendar(None, None, 1, Some(ticker_cursor.clone())), "without its schedule"),
        (calendar(Some("report"), None, 1, Some(ticker_cursor.clone())), "with another schedule"),
        (calendar(Some("ticker"), Some(from), 1, Some(ticker_cursor.clone())), "with another from"),
        (other_date, "on another date"),
    ] {
        let refused = rpc.refused(refused).await;
        assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{why}: {refused}");
    }
    let unknown = rpc.refused(calendar(Some("no_such_schedule"), None, 1, None)).await;
    assert_eq!(refusal(&unknown), (Code::Application, Some(ErrorCode::NotFound)), "{unknown}");

    let days = schedule_days(&rpc, date, 200).await;
    let names = |days: &[ScheduleDay]| -> Vec<String> { days.iter().map(|day| day.schedule.clone()).collect() };
    assert_eq!(names(&schedule_days(&rpc, date, 2).await), names(&days), "pages of two walk the same list as one page");
    let fires: Vec<(Timestamp, &str)> = days
        .iter()
        .map_while(|day| match &day.day {
            ScheduleDayState::Runs { first, .. } => Some((*first, day.schedule.as_str())),
            _ => None,
        })
        .collect();
    assert!(fires.is_sorted(), "by first occurrence, then name: {fires:?}");
    assert_eq!(fires.first(), Some(&(utc_midnight(date), "ticker")));
    let off: Vec<(&str, &str)> = days[fires.len()..]
        .iter()
        .map(|day| match &day.day {
            ScheduleDayState::Off { reason } => (day.schedule.as_str(), reason.as_str()),
            _ => panic!("the schedules that are off come last: {days:?}"),
        })
        .collect();
    assert!(!off.is_empty() && off.is_sorted(), "by name: {off:?}");
    assert!(off.iter().all(|(_, reason)| !reason.is_empty()), "each says why: {off:?}");
    assert!(days[0].paused, "{:?}", days[0]);
    start_ticker_by_hand_between_two_occurrences(&database).await;
    let ran = record_requests_after_two_runs(&database).await;
    assert_eq!(ran.len(), 2);
    for (run_id, due_at) in ran {
        let entries = rpc.call(calendar(Some("ticker"), Some(due_at.to_jiff()), 1, None)).await;
        let run = entries.items[0].run.as_ref().expect("the occurrence has an outcome");
        assert_eq!((run.run_id, run.status), (run_id, RunStatus::Skipped), "{entries:?}");
    }
    assert_each_day_tallies_its_occurrences(&rpc, date, &["ticker", "report"]).await;
}

/// An occurrence whose run has not finished shows that run, and the day counts it under its status, not
/// as an occurrence with no run.
#[tokio::test]
async fn the_calendar_shows_a_run_that_has_not_finished() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let date = utc_date(Timestamp::now()).yesterday().unwrap();
    let at = |hour: i8| utc_at(date, Time::new(hour, 0, 0, 0).unwrap());
    seed_occurrence(&database.pool, "report", "report", at(9), RunStatus::Succeeded).await;
    let queued = seed_occurrence(&database.pool, "report", "report", at(17), RunStatus::Queued).await;

    let entries = occurrences(&rpc, date, Some("report")).await;
    let shown = entries[1].run.as_ref().expect("the occurrence shows its queued run");
    assert_eq!((shown.run_id, shown.status, shown.reason.as_str()), (queued, RunStatus::Queued, "Queued."));
    assert_each_day_tallies_its_occurrences(&rpc, date, &["report"]).await;
}

/// Turning a date off that has begun keeps what already ran on it: the day ends at its last occurrence that
/// became something.
#[tokio::test]
async fn a_date_turned_off_keeps_the_runs_it_already_made() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let date = utc_date(Timestamp::now()).yesterday().unwrap();
    let nine = utc_at(date, Time::new(9, 0, 0, 0).unwrap());
    let ran = seed_occurrence(&database.pool, "report", "report", nine, RunStatus::Failed).await;
    turn_off(&database.pool, "report", &[date]).await;

    let entries = occurrences(&rpc, date, Some("report")).await;
    assert_eq!(entries.len(), 1, "17:00 was turned off: {entries:?}");
    assert_eq!(entries[0].run.as_ref().map(|run| run.run_id), Some(ran));
    let days = schedule_days(&rpc, date, 200).await;
    let day = days.iter().find(|day| day.schedule == "report").unwrap();
    let ScheduleDayState::Runs { occurrences: 1, no_run: 0, upcoming: 0, .. } = &day.day else {
        panic!("it ran once: {day:?}")
    };
    assert_each_day_tallies_its_occurrences(&rpc, date, &["report"]).await;
}

/// A finished run started by hand that names `ticker`, between two of its occurrences: it is no
/// occurrence.
async fn start_ticker_by_hand_between_two_occurrences(database: &Database) {
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
                    SELECT gen_random_uuid(), pipeline, first_task, now() FROM downbeat.chain
                     WHERE chain_id = (SELECT chain_id FROM downbeat.run WHERE schedule = 'ticker' LIMIT 1)
                    RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, schedule, chain_id,
                                   created_at, calls, status, reason, started_at, finished_at, for_date)
         SELECT gen_random_uuid(), r.task_name, r.queue, 0, r.due_at + interval '500 milliseconds', 'client',
                'ticker', c.chain_id, now(), 1, 'failed', 'Failed.', now(), now(), r.for_date
           FROM downbeat.run r, c
          WHERE r.schedule = 'ticker' AND r.finished_at IS NOT NULL
          ORDER BY r.due_at LIMIT 1",
    )
    .execute(&database.pool)
    .await
    .unwrap();
}

/// A request that made no run recorded on each of `ticker`'s first two occurrences that finished
/// a run: one a second after the run finished, one at the same instant. Each occurrence became
/// the request. Answers each run's id and due time.
async fn record_requests_after_two_runs(database: &Database) -> Vec<(Uuid, jiff_sqlx::Timestamp)> {
    sqlx::query_as(
        "INSERT INTO downbeat.occurrence_without_run (schedule, due_at, run_id, recorded_at, skipped_because)
         SELECT schedule, due_at, run_id, finished_at + CASE WHEN n = 1 THEN interval '1 second' ELSE interval '0' END,
                'already_done'
           FROM (SELECT r.*, row_number() OVER (ORDER BY r.due_at) AS n FROM downbeat.run r
                  WHERE r.schedule = 'ticker' AND r.started_by = 'schedule' AND r.finished_at IS NOT NULL) r
          WHERE n <= 2
         RETURNING run_id, due_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap()
}

/// The schedules list says which schedules cannot fire, with the latest error and since when, from
/// the failures recorded after the schedule last fired; a fire that succeeds clears it.
#[tokio::test]
async fn the_schedules_list_shows_a_schedule_that_cannot_fire_until_it_fires_again() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    // A new schedule is due at once, so the first pass fails, and the next is a minute away.
    let failed = "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE detail->>'event' = 'schedule_failed'
                                  AND schedule = 'on_a_panicking_rule_dates_rule_panics')";
    eventually(&database.pool, failed, SOON).await;
    let first_failure: jiff_sqlx::Timestamp = sqlx::query_scalar(
        "SELECT min(at) FROM downbeat.audit WHERE detail->>'event' = 'schedule_failed' AND schedule = 'on_a_panicking_rule_dates_rule_panics'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let first_failure = first_failure.to_jiff();

    let schedules = rpc.call(methods::SchedulesList { task: None }).await;
    let view = |name: &str| schedules.iter().find(|schedule| schedule.name == name).unwrap().clone();
    let failing = view("on_a_panicking_rule_dates_rule_panics").failing.expect("it cannot fire");
    assert_eq!(failing.since, first_failure);
    assert!(failing.error.contains("panicked"), "{failing:?}");
    assert_eq!(view("never_on_the_clock_crowd_00").failing, None);

    // What a fire that succeeds does to the schedule's state.
    sqlx::query(
        "UPDATE downbeat.schedule_state SET watermark = now() WHERE schedule = 'on_a_panicking_rule_dates_rule_panics'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let schedules = rpc.call(methods::SchedulesList { task: None }).await;
    let after = schedules.iter().find(|schedule| schedule.name == "on_a_panicking_rule_dates_rule_panics").unwrap();
    assert_eq!(after.failing, None);

    // Paused, it has nothing to run, but the rule still fails for its next time.
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('schedule', 'on_a_panicking_rule_dates_rule_panics', 'test', 'held')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = 'on_a_panicking_rule_dates_rule_panics'")
        .execute(&database.pool)
        .await
        .unwrap();
    let failed_again = "SELECT count(*) = 2 FROM downbeat.audit WHERE detail->>'event' = 'schedule_failed'
                         AND schedule = 'on_a_panicking_rule_dates_rule_panics'";
    eventually(&database.pool, failed_again, SOON).await;
    let schedules = rpc.call(methods::SchedulesList { task: None }).await;
    let paused = schedules.iter().find(|schedule| schedule.name == "on_a_panicking_rule_dates_rule_panics").unwrap();
    assert!(paused.failing.is_some(), "a paused schedule that cannot fire still shows so");
}
