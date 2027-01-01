//! Retries on the console's calendar: what a retried run's row says, and retrying from it.

use super::calendar::{failed_count, last_weekday, tally, texts};
use crate::support;

use downbeat::rpc::types::RunStatus;
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use support::console::Page;
use support::rpc::{Rpc, local_rpc_without_worker};
use support::schedules::{seed_follow_on, seed_occurrence, seed_retry, turn_off};
use support::{Console, Database, Ended, ended_yesterday, utc_at};
use uuid::Uuid;

struct Day {
    database: Database,
    _rpc: Rpc,
    console: Console,
    date: Date,
}

impl Day {
    /// The latest weekday, with no worker, so a retry stays queued.
    async fn fresh() -> Day {
        let database = Database::fresh().await;
        let rpc = local_rpc_without_worker(&database).await;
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

#[tokio::test]
async fn a_retried_schedule_is_no_longer_failed_and_names_who_retried_it() {
    let day = Day::fresh().await;
    let pool = &day.database.pool;
    let failed = seed_occurrence(pool, "dated", "dated", day.at(6, 0), RunStatus::Failed).await;
    assert_eq!(failed_count(&day.board().await).as_deref(), Some("1 failed"));

    let retry = seed_retry(pool, failed, "asha@example.com", RunStatus::Succeeded).await;
    seed_follow_on(pool, retry, "notes_dated", RunStatus::Succeeded).await;
    let board = day.board().await;
    assert_eq!(failed_count(&board), None);
    assert_eq!(became(&board, "dated"), "succeeded 07:01 retried by asha");
    let run = board.attribute("tr:has([data-test=schedule][title=dated]) [data-test=run]", "href");
    assert_eq!(run, Some(format!("/runs/{retry}")));
    let follow_on = texts(&board, "tbody:has([data-test=schedule][title=dated]) [data-test=follow-on] td.now");
    assert!(follow_on[0].starts_with("succeeded "), "what the retry started: {follow_on:?}");

    let list = day.console.page(&format!("/calendar?date={}&schedule=dated", day.date)).await;
    assert!(texts(&list, "[data-test=entry]")[0].contains("retried by asha@example.com"));
}

/// A run a person started is new work of its own: the schedule's row and counts stay as they were.
#[tokio::test]
async fn run_now_changes_nothing_on_the_board() {
    let day = Day::fresh().await;
    seed_occurrence(&day.database.pool, "report", "report", day.at(9, 0), RunStatus::Failed).await;
    let shown = |board: &Page| [became(board, "report"), tally(board).join(" ")];
    let before = shown(&day.board().await);
    let started = day.console.act("/tasks/report/schedules/report/run-now", &[]).await;
    assert_eq!(started.status, 200);
    assert_eq!(shown(&day.board().await), before);
}

/// As for a schedule's own run: a retry of a task that starts after it, cancelled before it did anything, is
/// not what became of the task. One that never did more than skip still says so.
#[tokio::test]
async fn a_follow_on_tasks_retry_that_did_no_work_hides_no_failure() {
    let day = Day::fresh().await;
    let pool = &day.database.pool;
    let ran = seed_occurrence(pool, "dated", "dated", day.at(6, 0), RunStatus::Succeeded).await;
    let failed = seed_follow_on(pool, ran, "notes_dated", RunStatus::Failed).await;
    seed_retry(pool, failed, "asha@example.com", RunStatus::Cancelled).await;
    let follow_on = "tbody:has([data-test=schedule][title=dated]) [data-test=follow-on] td.now";
    let board = day.board().await;
    assert!(texts(&board, follow_on)[0].starts_with("failed "), "{:?}", texts(&board, follow_on));
    assert_eq!(failed_count(&board).as_deref(), Some("1 failed"));

    let only_skipped = "UPDATE downbeat.run SET status = 'skipped' WHERE run_id = $1";
    sqlx::query(only_skipped).bind(failed).execute(pool).await.unwrap();
    assert!(!texts(&day.board().await, follow_on)[0].starts_with("not started"));
}

/// The Retry button of the first element `row` (CSS) matches: where it posts, and the board's own fields with
/// the button's.
fn retry_of(page: &Page, row: &str) -> (String, Vec<(String, String)>) {
    let button = format!("{row} [data-test=retry]");
    let posts_to = page.attribute(&button, "formaction").expect("a button that retries");
    let field = |name| page.attribute(&button, name).unwrap();
    let mut fields = page.fields("form#turn-off input[name]");
    fields.push((field("name"), field("value")));
    (posts_to, fields)
}

fn borrowed(fields: &[(String, String)]) -> Vec<(&str, &str)> {
    fields.iter().filter(|(name, _)| name != "csrf").map(|(name, value)| (name.as_str(), value.as_str())).collect()
}

/// The row a schedule has on the board.
fn row_of(schedule: &str) -> String {
    format!("#row-{schedule}")
}

/// A failed run is retried from its row, from the Failed view, and the board comes back with the row still
/// there, though it is no longer failed; so for a task that starts after a schedule, whose row stays open.
#[tokio::test]
async fn a_failed_row_is_retried_from_the_calendar_and_stays_in_view() {
    let day = Day::fresh().await;
    let pool = &day.database.pool;
    seed_occurrence(pool, "report", "report", day.at(17, 0), RunStatus::Failed).await;
    let ran = seed_occurrence(pool, "dated", "dated", day.at(6, 0), RunStatus::Succeeded).await;
    seed_follow_on(pool, ran, "notes_dated", RunStatus::Failed).await;
    let failures = format!("/calendar?date={}&show=failed", day.date);
    let board = day.console.page(&failures).await;
    assert_eq!(board.texts("schedule"), ["report", "dated"]);

    let (posts_to, fields) = retry_of(&board, &row_of("report"));
    let preview = day.console.preview(&posts_to, &borrowed(&fields)).await;
    assert!(preview.text("effects").unwrap().contains("Would run report again"), "{:?}", preview.text("effects"));
    let back = day.console.act(&posts_to, &borrowed(&fields)).await;
    assert_eq!(failed_count(&back).as_deref(), Some("1 failed"), "one is left");
    assert!(back.texts("schedule").contains(&"report".to_owned()), "the row stays: {:?}", back.texts("schedule"));
    assert!(became(&back, "report").starts_with("queued "), "{}", became(&back, "report"));
    assert!(became(&back, "report").contains("retried by "), "{}", became(&back, "report"));
    let next_day = back.attribute("[data-test=next-day]", "href").unwrap();
    assert!(!next_day.contains("row="), "it is kept in view only on coming back: {next_day}");

    let (posts_to, fields) = retry_of(&back, "[data-test=follow-on]");
    let back = day.console.act(&posts_to, &borrowed(&fields)).await;
    assert!(back.texts("schedule").contains(&"dated".to_owned()));
    assert!(back.attribute(&format!("{} details.starts", row_of("dated")), "open").is_some(), "its tasks stay open");
    assert!(texts(&back, "[data-test=follow-on] td.now")[0].starts_with("queued "));
}

/// An occurrence is retried from its schedule's list, which comes back, as Back does.
#[tokio::test]
async fn a_failed_occurrence_is_retried_from_its_schedules_list() {
    let day = Day::fresh().await;
    let pool = &day.database.pool;
    seed_occurrence(pool, "report", "report", day.at(9, 0), RunStatus::Failed).await;
    seed_occurrence(pool, "report", "report", day.at(17, 0), RunStatus::Succeeded).await;
    let address = format!("/calendar?date={}&schedule=report", day.date);
    let list = day.console.page(&address).await;
    assert_eq!(list.texts("retry").len(), 1, "only the failed one");
    let posts_to = list.attribute("form:has([data-test=retry])", "action").unwrap();
    let fields = list.fields("form:has([data-test=retry]) input[name]");
    assert!(fields.iter().any(|(name, _)| name == "csrf"), "a browser posts only what the form has");

    let preview = day.console.preview(&posts_to, &borrowed(&fields)).await;
    assert_eq!(preview.attribute("[data-test=back]", "href"), Some(address));
    let back = day.console.act(&posts_to, &borrowed(&fields)).await;
    assert_eq!(back.attribute("#filter-schedule [selected]", "value").as_deref(), Some("report"));
    assert!(texts(&back, "[data-test=entry]")[0].contains("queued "), "{:?}", texts(&back, "[data-test=entry]"));
}

/// Back shows the board with its ticks, and the row in view though the board was folded; so it does for a run
/// whose history was deleted meanwhile.
#[tokio::test]
async fn back_from_a_retry_keeps_what_was_ticked() {
    let day = Day::fresh().await;
    seed_occurrence(&day.database.pool, "report", "report", day.at(17, 0), RunStatus::Failed).await;
    let folded = day.console.page(&format!("/calendar?date={}&fold=1", day.date)).await;
    let pipeline = format!("[data-test=pipeline] > details:has({})", row_of("report"));
    assert!(folded.attribute(&pipeline, "open").is_none());
    let (posts_to, mut fields) = retry_of(&folded, &row_of("report"));
    fields.push(("schedule".to_owned(), "dated".to_owned()));
    let preview = day.console.preview(&posts_to, &borrowed(&fields)).await;
    let back = day.console.back(&preview).await;
    assert_eq!(back.status, 200);
    assert!(back.attribute("input[name=schedule][value=dated]", "checked").is_some());
    assert!(back.attribute(&pipeline, "open").is_some());
    let runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&day.database.pool).await.unwrap();
    assert_eq!(runs, 1, "a preview starts nothing");

    sqlx::query("DELETE FROM downbeat.run").execute(&day.database.pool).await.unwrap();
    let back = day.console.back(&preview).await;
    assert_eq!(back.status, 200);
    assert!(back.attribute("input[name=schedule][value=dated]", "checked").is_some());
}

/// Nothing but a run on show that left its work not done has the button. A schedule that is fine now links its older
/// failures.
#[tokio::test]
async fn retry_shows_only_where_the_run_on_show_left_its_work_not_done() {
    let day = Day::fresh().await;
    let pool = &day.database.pool;
    let missed = seed_occurrence(pool, "dated", "dated", day.at(6, 0), RunStatus::Expired).await;
    assert_eq!(day.board().await.texts("retry").len(), 1, "it never started");
    let quietly = "UPDATE downbeat.run SET expired_quietly = true WHERE run_id = $1";
    sqlx::query(quietly).bind(missed).execute(pool).await.unwrap();
    assert!(day.board().await.texts("retry").is_empty(), "the product calls that routine");
    sqlx::query("DELETE FROM downbeat.run").execute(pool).await.unwrap();
    for status in [RunStatus::Succeeded, RunStatus::Cancelled, RunStatus::Skipped, RunStatus::Queued] {
        let ran = seed_occurrence(pool, "dated", "dated", day.at(6, 0), status).await;
        assert!(day.board().await.texts("retry").is_empty(), "{status}");
        sqlx::query("DELETE FROM downbeat.run WHERE run_id = $1").bind(ran).execute(pool).await.unwrap();
    }
    let older = seed_occurrence(pool, "report", "report", day.at(9, 0), RunStatus::Failed).await;
    seed_occurrence(pool, "report", "report", day.at(17, 0), RunStatus::Succeeded).await;
    let board = day.board().await;
    assert!(board.texts("retry").is_empty(), "its latest run is fine");
    let failures = board.attribute(&format!("{} [data-test=failures]", row_of("report")), "href").unwrap();
    let runs = day.console.page(&failures).await;
    assert_eq!(runs.texts("run-link"), [older.to_string()[28..].to_owned()]);

    seed_occurrence(pool, "dated", "dated", day.at(6, 0), RunStatus::Failed).await;
    turn_off(pool, "dated", &[day.date]).await;
    assert!(day.board().await.texts("retry").is_empty(), "a turned-off row keeps its room for the way back");
}

/// What the server would refuse is not offered: a retry or a restart of a task that is off, or that the definition no
/// longer has.
#[tokio::test]
async fn a_run_of_a_task_that_cannot_run_offers_no_retry() {
    let day = Day::fresh().await;
    let offered = async |task| {
        let run = ended_yesterday(&day.database.pool, Ended::new(task, "failed")).await;
        let page = day.console.page(&format!("/runs/{run}")).await;
        ["retry", "restart", "mark-succeeded"].map(|action| page.text(action).is_some())
    };
    assert_eq!(offered("report").await, [true, true, true]);
    assert_eq!(offered("switched_off").await, [false, false, true], "its work may have been done elsewhere");
    assert_eq!(offered("gone_since").await, [false, false, false]);
}

/// One skipped because a task it needs was not done has work left, unlike one that had nothing to do.
#[tokio::test]
async fn a_run_skipped_for_a_need_can_be_retried() {
    let day = Day::fresh().await;
    let pool = &day.database.pool;
    let ran = seed_occurrence(pool, "dated", "dated", day.at(6, 0), RunStatus::Succeeded).await;
    let skipped = seed_follow_on(pool, ran, "notes_dated", RunStatus::Skipped).await;
    let chain = "SELECT chain_id FROM downbeat.run WHERE run_id = $1";
    let chain: Uuid = sqlx::query_scalar(chain).bind(skipped).fetch_one(pool).await.unwrap();
    let offered = async || {
        let run = day.console.page(&format!("/runs/{skipped}")).await;
        let chain = day.console.page(&format!("/chains/{chain}")).await;
        [day.board().await, run, chain].map(|page| page.texts("retry").len())
    };
    assert_eq!(offered().await, [0, 0, 0]);
    let for_a_need = "UPDATE downbeat.run SET skipped_because = 'need_not_met' WHERE run_id = $1";
    sqlx::query(for_a_need).bind(skipped).execute(pool).await.unwrap();
    assert_eq!(offered().await, [1, 1, 1], "on the calendar, on its own page and on its chain's");

    // The same for a schedule's own run, until its retry says what became of it.
    let own = seed_occurrence(pool, "report", "report", day.at(17, 0), RunStatus::Skipped).await;
    let of_the_row =
        async || day.board().await.attribute(&format!("{} [data-test=retry]", row_of("report")), "formaction");
    assert_eq!(of_the_row().await, None, "it had nothing to do");
    sqlx::query(for_a_need).bind(own).execute(pool).await.unwrap();
    assert_eq!(of_the_row().await, Some(format!("/calendar/runs/{own}/retry")));
    let retry = seed_retry(pool, own, "asha@example.com", RunStatus::Succeeded).await;
    assert_eq!(of_the_row().await, None);
    let run = day.board().await.attribute(&format!("{} [data-test=run]", row_of("report")), "href");
    assert_eq!(run, Some(format!("/runs/{retry}")));
}
