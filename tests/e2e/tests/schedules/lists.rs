//! Schedules fire on time, two servers never fire the same occurrence twice, and the schedules
//! list and the calendar show each one's runs, next time and pause.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::scheduling_tasks::is_odd_day;
use std::time::Duration;

use downbeat::rpc::methods;
use downbeat::rpc::types::{PauseKind, RunStatus, ScheduleView};
use downbeat::testing::Schedules;
use jiff::Timestamp;
use jiff::civil::Time;
use serde_json::json;
use support::rpc::local_rpc_in;
use support::{App, Database, SOON, eventually, utc_at, utc_date};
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
    let calendar = rpc.call(methods::CalendarGet { date: Some(date) }).await;

    // Runs after midnight belong to the next day's calendar.
    for (run_id, due_at) in runs.iter().filter(|(_, due_at)| utc_date(*due_at) == date) {
        let entry = calendar
            .entries
            .iter()
            .find(|entry| entry.schedule == "ticker" && entry.at == *due_at)
            .expect("the occurrence is on the calendar");
        let shown = entry.run.as_ref().expect("a finished occurrence shows its run");
        assert_eq!((shown.run_id, shown.status), (*run_id, RunStatus::Succeeded), "{entry:?}");
    }
    let ticker: Vec<_> = calendar.entries.iter().filter(|entry| entry.schedule == "ticker").collect();
    assert!(ticker.iter().all(|entry| entry.paused), "every occurrence shows the pause");
    let ids: Vec<Uuid> = runs.iter().map(|(run_id, _)| *run_id).collect();
    let elsewhere = calendar.entries.iter().filter(|entry| entry.schedule != "ticker");
    assert!(
        elsewhere.filter_map(|entry| entry.run.as_ref()).all(|run| !ids.contains(&run.run_id)),
        "another schedule's occurrences do not show ticker's runs"
    );
}

/// The schedules list says which schedules cannot fire, with the latest error and since when, from
/// the failures recorded after the schedule last fired; a fire that succeeds clears it.
#[tokio::test]
async fn the_schedules_list_shows_a_schedule_that_cannot_fire_until_it_fires_again() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.schedule_state WHERE schedule = 'on_a_panicking_rule_dates_rule_panics')",
        SOON,
    )
    .await;
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '1 hour'
          WHERE schedule = 'on_a_panicking_rule_dates_rule_panics'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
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
