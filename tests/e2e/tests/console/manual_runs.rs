//! Retries and runs a person started, on the console's calendar: a retried occurrence shows its retry, and
//! a manual run shows beside its schedule, on the board and in the list the board leads to.

use super::calendar::{last_weekday, texts};
use crate::support;

use downbeat::rpc::types::RunStatus;
use downbeat_e2e::ScheduleGroup;
use jiff::civil::{Date, Time};
use jiff::{Timestamp, ToSpan};
use support::console::Page;
use support::rpc::{Rpc, local_rpc_with, local_rpc_without_worker};
use support::schedules::{Start, seed_follow_on, seed_occurrence, seed_retry, seed_start, turn_off};
use support::{Console, Database, fresh_local_console, utc_at};

/// A succeeded run of `report` a person started from its task.
const REPORT: Start<'_> =
    Start { task: "report", schedule: None, by: "person", dry_run: false, status: RunStatus::Succeeded };

struct Day {
    database: Database,
    _rpc: Rpc,
    console: Console,
    date: Date,
}

impl Day {
    async fn of(schedules: ScheduleGroup) -> Day {
        let database = Database::fresh().await;
        let rpc = match schedules {
            ScheduleGroup::Base => local_rpc_without_worker(&database).await,
            group => local_rpc_with(&database, &["server"], group, &[]).await,
        };
        let console = Console::new(&rpc.base);
        Day { database, _rpc: rpc, console, date: last_weekday() }
    }

    fn at(&self, hour: i8, minute: i8) -> Timestamp {
        utc_at(self.date, Time::new(hour, minute, 0, 0).unwrap())
    }

    async fn board(&self) -> Page {
        self.console.page(&format!("/calendar?date={}", self.date)).await
    }
}

/// What a schedule's row says it became.
fn became(page: &Page, schedule: &str) -> String {
    let row = format!("tr:has([data-test=schedule][title={schedule}]) [data-test=counts]");
    texts(page, &row).pop().unwrap_or_else(|| panic!("a row of {schedule}"))
}

/// The page a schedule's manual runs lead to.
async fn led_to(day: &Day, page: &Page, row: &str) -> Page {
    let address = page.attribute(&format!("{row} [data-test=manual]"), "href").expect("a link to the runs");
    let (address, section) = address.split_once('#').expect("to their section");
    let page = day.console.page(address).await;
    assert_eq!(page.attribute(&format!("#{section}"), "data-test").as_deref(), Some("started-by-a-person"));
    page
}

#[tokio::test]
async fn a_retried_schedule_is_no_longer_failed_and_names_who_retried_it() {
    let day = Day::of(ScheduleGroup::Base).await;
    let pool = &day.database.pool;
    let failed = seed_occurrence(pool, "dated", "dated", day.at(6, 0), RunStatus::Failed).await;
    assert_eq!(texts(&day.board().await, "[data-test=show-failed]"), ["Failed 1"]);

    let retry = seed_retry(pool, failed, "asha@example.com", RunStatus::Succeeded).await;
    seed_follow_on(pool, retry, "notes_dated", RunStatus::Succeeded).await;
    let board = day.board().await;
    assert_eq!(texts(&board, "[data-test=show-failed]"), ["Failed 0"]);
    assert_eq!(became(&board, "dated"), "succeeded 07:01 · retried by asha");
    let run = board.attribute("tr:has([data-test=schedule][title=dated]) [data-test=run]", "href");
    assert_eq!(run, Some(format!("/runs/{retry}")));
    let follow_on = texts(&board, "tbody:has([data-test=schedule][title=dated]) [data-test=follow-on] td.now");
    assert!(follow_on[0].starts_with("succeeded "), "what the retry started: {follow_on:?}");
    assert!(texts(&board, "[data-test=manual]").is_empty(), "the retry shows where its run is");

    let list = day.console.page(&format!("/calendar?date={}&schedule=dated", day.date)).await;
    assert!(texts(&list, "[data-test=entry]")[0].contains("retried by asha@example.com"));
}

#[tokio::test]
async fn a_run_started_by_a_person_shows_beside_its_schedule_and_is_not_counted() {
    let day = Day::of(ScheduleGroup::Base).await;
    let pool = &day.database.pool;
    seed_occurrence(pool, "report", "report", day.at(9, 0), RunStatus::Succeeded).await;
    seed_occurrence(pool, "report", "report", day.at(17, 0), RunStatus::Failed).await;
    let before = day.board().await;
    let without = became(&before, "report");

    let fixed = seed_start(pool, Start { schedule: Some("report"), ..REPORT }, day.at(18, 5)).await;
    let board = day.board().await;
    assert_eq!(became(&board, "report"), format!("{without}+1 manual succeeded 18:06"), "its own failure stays");
    for unchanged in ["[data-test=show-failed]", "[data-test=pipeline-now]"] {
        assert_eq!(texts(&board, unchanged), texts(&before, unchanged));
    }

    // A start names no schedule, and is one more; a failure of it is not the schedule's.
    seed_start(pool, Start { status: RunStatus::Failed, ..REPORT }, day.at(19, 0)).await;
    let board = day.board().await;
    assert_eq!(became(&board, "report"), format!("{without}+2 manual failed 19:01"));
    assert_eq!(texts(&board, "[data-test=show-failed]"), texts(&before, "[data-test=show-failed]"));
    let list = led_to(&day, &board, "tr:has([data-test=schedule][title=report])").await;
    assert_eq!(list.texts("run-link").len(), 2, "as many as the board says");
    assert_eq!(list.texts("started-by"), ["asha@example.com", "asha@example.com"]);
    let newest_first = texts(&list, "[data-test=run-row] [data-test=run-link]");
    assert_eq!(newest_first[1], fixed.to_string()[28..]);
    assert_eq!(list.texts("entry").len(), 2, "and the schedule's own occurrences");

    // The latest is the one shown, whether it named the schedule or not.
    seed_start(pool, Start { schedule: Some("report"), ..REPORT }, day.at(20, 0)).await;
    assert_eq!(became(&day.board().await, "report"), format!("{without}+3 manual succeeded 20:01"));
}

/// Run now, pressed in the console, shows beside its schedule today.
#[tokio::test]
async fn run_now_shows_on_todays_calendar() {
    let (database, _app, console) = fresh_local_console().await;
    let run = console.act("/tasks/report/schedules/report/run-now", &[]).await;
    assert_eq!(run.status, 200);
    let board = console.page("/calendar").await;
    assert!(became(&board, "report").contains("+1 manual "), "{}", became(&board, "report"));
    drop(database);
}

#[tokio::test]
async fn retries_dry_runs_and_program_starts_are_not_manual() {
    let day = Day::of(ScheduleGroup::Base).await;
    let pool = &day.database.pool;
    let failed = seed_occurrence(pool, "report", "report", day.at(9, 0), RunStatus::Failed).await;
    seed_retry(pool, failed, "asha@example.com", RunStatus::Cancelled).await;
    seed_start(pool, Start { dry_run: true, ..REPORT }, day.at(10, 0)).await;
    let program = seed_start(pool, Start { by: "client", status: RunStatus::Failed, ..REPORT }, day.at(11, 0)).await;
    seed_retry(pool, program, "asha@example.com", RunStatus::Succeeded).await;
    assert!(texts(&day.board().await, "[data-test=manual]").is_empty());

    // A person's run stays one when a program retries it, and a person's retry of it is one more.
    let person = seed_start(pool, Start { status: RunStatus::Failed, ..REPORT }, day.at(12, 0)).await;
    let by_program = seed_retry(pool, person, "a-program", RunStatus::Succeeded).await;
    sqlx::query("UPDATE downbeat.run SET started_by = 'client' WHERE run_id = $1")
        .bind(by_program)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(texts(&day.board().await, "[data-test=manual]"), ["+1 manual failed 12:01"]);
    let again = seed_start(pool, Start { status: RunStatus::Failed, ..REPORT }, day.at(14, 0)).await;
    seed_retry(pool, again, "ravi@example.com", RunStatus::Succeeded).await;
    assert_eq!(texts(&day.board().await, "[data-test=manual]"), ["+3 manual succeeded 15:01"]);
}

/// On a day off the schedule's line still says what a person ran, and the fold of such lines how many. A
/// start that names no schedule is on the task's first one alone.
#[tokio::test]
async fn a_manual_run_shows_on_a_day_its_schedule_is_off() {
    let day = Day::of(ScheduleGroup::Rules).await;
    let pool = &day.database.pool;
    let never = Start { task: "never_on_the_clock", ..REPORT };
    seed_start(pool, never, day.at(4, 0)).await;
    // A retry of a Run now names no schedule itself, and is one more of the schedule that was run.
    let missed = Some("never_on_the_clock_missed_at_three");
    let failed = seed_start(pool, Start { schedule: missed, status: RunStatus::Failed, ..never }, day.at(5, 0)).await;
    seed_retry(pool, failed, "asha@example.com", RunStatus::Succeeded).await;
    turn_off(pool, "report", &[day.date]).await;
    seed_start(pool, REPORT, day.at(6, 0)).await;

    let board = day.board().await;
    let row = became(&board, "report");
    assert!(row.contains("turned off") && row.contains("+1 manual succeeded 06:01"), "{row}");
    let folded = texts(&board, "summary:has([data-test=manual-folded])");
    assert!(folded.len() == 1 && folded[0].contains("off · +3 manual · "), "{folded:?}");
    let lines = texts(&board, "[data-test=day-off]:has([data-test=manual])");
    assert_eq!(lines.len(), 2, "each on its own line: {lines:?}");
    for (schedule, count, says) in [
        (
            "never_on_the_clock_never_fires",
            1,
            "Run now of never_on_the_clock_never_fires, and starts of never_on_the_clock that name no schedule",
        ),
        ("never_on_the_clock_missed_at_three", 2, "Run now of never_on_the_clock_missed_at_three"),
    ] {
        let line =
            lines.iter().find(|line| line.starts_with(schedule)).unwrap_or_else(|| panic!("{schedule}: {lines:?}"));
        assert!(line.contains(&format!("+{count} manual succeeded")), "{line}");
        let list =
            led_to(&day, &board, &format!("[data-test=day-off]:has(a[href$='schedule={schedule}#manual'])")).await;
        assert_eq!(list.texts("run-link").len(), count);
        assert_eq!(list.text("started-by-which").as_deref(), Some(says));
    }
}

/// A manual run is on the day it finished, as on the runs page, or was made while it has not. The list
/// holds fifty, then leads to that page for the day.
#[tokio::test]
async fn a_manual_run_is_on_the_day_it_finished() {
    let day = Day::of(ScheduleGroup::Base).await;
    let pool = &day.database.pool;
    let midnight = day.at(0, 0);
    seed_start(pool, REPORT, midnight - 30.seconds()).await;
    seed_start(pool, REPORT, midnight - 2.minutes()).await;
    seed_start(pool, REPORT, midnight + 24.hours() - 30.seconds()).await;
    let queued = seed_start(pool, REPORT, day.at(8, 0)).await;
    let unfinished = "UPDATE downbeat.run SET status = 'queued', reason = NULL, started_at = NULL, finished_at = NULL
                       WHERE run_id = $1";
    sqlx::query(unfinished).bind(queued).execute(pool).await.unwrap();
    assert_eq!(texts(&day.board().await, "[data-test=manual]"), ["+2 manual queued 08:00"]);
    let running = "UPDATE downbeat.run SET status = 'running', lease_owner = 'w-1', started_at = now(),
                          function_started_at = now() - interval '10 minutes' WHERE run_id = $1";
    sqlx::query(running).bind(queued).execute(pool).await.unwrap();
    let list = led_to(&day, &day.board().await, "tr:has([data-test=schedule][title=report])").await;
    let reason = list.text("run-reason").unwrap();
    assert!(reason.starts_with("Running on w-1 for 10m"), "as the runs page says it: {reason}");

    for minute in 0..49 {
        seed_start(pool, REPORT, day.at(9, minute)).await;
    }
    let board = day.board().await;
    assert_eq!(texts(&board, "[data-test=manual]"), ["+51 manual running 08:00"]);
    let list = led_to(&day, &board, "tr:has([data-test=schedule][title=report])").await;
    assert_eq!(list.texts("run-link").len(), 50);
    let all = list.attribute("[data-test=manual-more]", "href").expect("the rest is on the runs page");
    let runs = day.console.page(&all).await;
    assert_eq!(runs.texts("run-link").len(), 50, "a page of them");
    assert!(all.contains("started_by=person") && all.contains(&format!("from={}T00%3A00", day.date)), "{all}");
}
