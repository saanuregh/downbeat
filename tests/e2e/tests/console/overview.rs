//! The console's overview: which tasks are not done and why, retrying them in place, and the tasks worth
//! improving. Runs are put straight into the history, each for a day and ended at a time of the test's choosing.

mod in_search;
mod on_task_pages;
mod retrying;

use crate::support;

use downbeat::rpc::types::{Done, PauseKind, PauseRequest};
use downbeat_e2e::ScheduleGroup;
use jiff::Timestamp;
use support::console::Page;
use support::rpc::{Rpc, local_rpc_with, pause};
use support::{Console, Database, execute, snapshot, utc_today};
use uuid::Uuid;

/// The stand-in person `DOWNBEAT_LOCAL` acts as.
const PERSON: &str = "local@localhost";

/// A finished run: `for_days_ago` is the day it is for, `ended` how many minutes ago it ended.
#[derive(Clone, Copy)]
struct Past<'a> {
    task: &'a str,
    status: &'a str,
    for_days_ago: i32,
    ended: i32,
    reason: &'a str,
    skipped_because: Option<&'a str>,
    /// The chain it is a retry in, and who retried it.
    retry: Option<(Uuid, &'a str)>,
    dry_run: bool,
    expired_quietly: bool,
    failures: i32,
}

impl<'a> Past<'a> {
    fn new(task: &'a str, status: &'a str, for_days_ago: i32, ended: i32) -> Self {
        Past {
            task,
            status,
            for_days_ago,
            ended,
            reason: match status {
                "failed" => "Failed: the feed said no.",
                "succeeded" => "Succeeded.",
                _ => "It ended.",
            },
            skipped_because: None,
            retry: None,
            dry_run: false,
            expired_quietly: false,
            failures: 0,
        }
    }

    fn because(self, reason: &'a str) -> Self {
        Past { reason, ..self }
    }
}

/// A server with no worker, so that what is retried stays queued.
struct Seen {
    database: Database,
    rpc: Rpc,
    console: Console,
}

impl Seen {
    async fn fresh() -> Seen {
        let database = Database::fresh().await;
        support::worker_serving(&database).await;
        execute(&database, "UPDATE downbeat.worker SET queues = '{\"default\": 1}'").await;
        let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Base, &[]).await;
        let console = Console::new(&rpc.base);
        Seen { database, rpc, console }
    }

    /// Puts the run into the history and returns its id and its chain's.
    async fn ran(&self, past: Past<'_>) -> (Uuid, Uuid) {
        let run = Uuid::new_v4();
        let chain = match past.retry {
            Some((chain, _)) => chain,
            None => sqlx::query_scalar(
                "INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
                 VALUES (gen_random_uuid(), 'basics', $1, now() - make_interval(mins => $2 + 1)) RETURNING chain_id",
            )
            .bind(past.task)
            .bind(past.ended)
            .fetch_one(&self.database.pool)
            .await
            .unwrap(),
        };
        sqlx::query(
            "INSERT INTO downbeat.run (run_id, task_name, queue, due_at, started_by, actor, chain_id, for_date, created_at,
                                       started_at, finished_at, calls, failures, status, skipped_because, reason,
                                       dry_run, expired_quietly)
             SELECT $1, $2, 'default', at, CASE WHEN $3::text IS NULL THEN 'schedule' ELSE 'person' END, $3, $4,
                    (now() AT TIME ZONE 'UTC')::date - $5, at, at, at + interval '1 minute', 1, $6, $7, $8, $9, $10,
                    $11
               FROM (SELECT now() - make_interval(mins => $12 + 1) AS at) began",
        )
        .bind(run)
        .bind(past.task)
        .bind(past.retry.map(|(_, by)| by))
        .bind(chain)
        .bind(past.for_days_ago)
        .bind(past.failures)
        .bind(past.status)
        .bind(past.skipped_because)
        .bind(past.reason)
        .bind(past.dry_run)
        .bind(past.expired_quietly)
        .bind(past.ended)
        .execute(&self.database.pool)
        .await
        .unwrap();
        (run, chain)
    }

    /// As a server that came back does, records that no server made the schedule's starts from `first` to `last`.
    async fn dropped(&self, schedule: &str, first: Timestamp, last: Timestamp) {
        self.dropped_as(schedule, first, last, false).await;
    }

    async fn dropped_as(&self, schedule: &str, first: Timestamp, last: Timestamp, quiet: bool) {
        let count = if first == last { 1 } else { 2 };
        sqlx::query(
            "INSERT INTO downbeat.audit (actor, action, task_name, schedule, detail) VALUES ('server', 'event', $1, $1, $2)",
        )
        .bind(schedule)
        .bind(serde_json::json!({ "event": "occurrences_dropped", "schedule": schedule, "count": count,
                                  "at_least": false, "quiet": quiet, "first": first, "last": last }))
        .execute(&self.database.pool)
        .await
        .unwrap();
    }

    /// As a server does whose rule for this schedule fails.
    async fn blocked(&self, schedule: &str) {
        sqlx::query(
            "UPDATE downbeat.schedule_state SET watermark = now() - interval '1 hour', next_due_at = now() + interval '1 hour'
              WHERE schedule = $1",
        )
        .bind(schedule)
        .execute(&self.database.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO downbeat.audit (actor, action, task_name, schedule, detail)
             VALUES ('server', 'event', $1, $1, '{\"event\": \"schedule_failed\", \"error\": \"the rule failed\"}')",
        )
        .bind(schedule)
        .execute(&self.database.pool)
        .await
        .unwrap();
    }

    async fn overview(&self) -> Page {
        self.console.page("/").await
    }

    /// Confirms the form at `path` with these runs, and answers what came back.
    async fn confirm(&self, path: &str, runs: &[Uuid]) -> reqwest::Response {
        let csrf = self.console.csrf().await;
        let runs: Vec<String> = runs.iter().map(Uuid::to_string).collect();
        let mut fields = vec![("csrf", csrf.as_str()), ("confirm", "yes")];
        fields.extend(runs.iter().map(|run| ("run", run.as_str())));
        self.console.post(path, &fields).await
    }
}

/// The rows of tasks that are not done, each its name, why it is listed, and its days.
fn rows(page: &Page) -> Vec<[String; 3]> {
    let of = |hook: &str| {
        let selector = format!("[data-test=\"not-done-task\"] [data-test=\"{hook}\"]");
        super::calendar::texts(page, &selector)
    };
    let (tasks, why, days) = (of("task"), of("why"), of("days"));
    tasks.into_iter().zip(why).zip(days).map(|((task, why), days)| [task, why, days]).collect()
}

fn listed(page: &Page) -> Vec<String> {
    rows(page).into_iter().map(|[task, ..]| task).collect()
}

fn day_name(days_ago: i64) -> String {
    utc_today().saturating_sub(jiff::Span::new().days(days_ago)).strftime("%a %-d").to_string()
}

#[tokio::test]
async fn the_title_is_the_answer() {
    let seen = Seen::fresh().await;
    let title = async || seen.overview().await.text("heading").unwrap();
    assert!(title().await.starts_with("Nothing has run yet"), "{}", title().await);
    assert_eq!(seen.overview().await.text("workers"), None, "workers only when something is wrong");

    seen.ran(Past::new("undated_parent", "succeeded", 0, 5)).await;
    assert!(title().await.starts_with("Everything due is done"), "{}", title().await);

    seen.ran(Past::new("dated_target", "failed", 0, 4)).await;
    let one = title().await;
    assert!(one.starts_with("1 of ") && one.ends_with(" tasks is not done"), "{one}");

    let everything = PauseRequest::new("maintenance").until_resumed();
    let _: Done = seen.rpc.call(pause(PauseKind::All, None, everything)).await;
    assert!(title().await.starts_with("Everything is paused"), "{}", title().await);
    let state = seen.overview().await.text("paused-everything").unwrap();
    assert!(state.contains("maintenance"), "{state}");

    execute(&seen.database, "DELETE FROM downbeat.worker").await;
    assert!(title().await.starts_with("No worker is running"), "{}", title().await);
    let page = seen.overview().await;
    assert_eq!(page.text("workers").as_deref(), Some("0 workers"));
    assert!(page.text("last-ended").unwrap().starts_with("last run ended "), "since when");
}

/// Where each part of the page starts, in the order they stand.
fn order<'a>(page: &Page, parts: &[&'a str]) -> Vec<&'a str> {
    let html = page.html.html();
    let mut found: Vec<(usize, &str)> =
        parts.iter().filter_map(|part| Some((html.find(&format!("data-test=\"{part}\""))?, *part))).collect();
    found.sort_unstable();
    found.into_iter().map(|(_, part)| part).collect()
}

#[tokio::test]
async fn what_is_not_done_comes_before_the_chart_and_what_is_running_after_it() {
    let seen = Seen::fresh().await;
    support::seed_queued(&seen.database, "echo", 1).await;
    support::start_first_runs(&seen.database, 1).await;
    seen.rpc.pause_until_resumed(PauseKind::Queue, "quick", "maintenance").await;
    let parts = ["not-done", "waiting", "beat", "paused", "running"];
    assert_eq!(order(&seen.overview().await, &parts), ["beat", "paused", "running"]);

    seen.ran(Past::new("dated_target", "failed", 0, 4)).await;
    support::seed_queued(&seen.database, "echo", 1).await;
    execute(&seen.database, "UPDATE downbeat.run SET run_at = now() - interval '2 hours' WHERE status = 'queued'")
        .await;
    assert_eq!(order(&seen.overview().await, &parts), parts);
}

#[tokio::test]
async fn a_missing_day_is_listed_with_its_reason_whatever_a_later_day_did() {
    let seen = Seen::fresh().await;
    // Its day matters, because it takes the date; the other's does not.
    for task in ["dated_target", "keeps_three"] {
        seen.ran(Past::new(task, "failed", 2, 2880)).await;
        seen.ran(Past::new(task, "succeeded", 1, 1440)).await;
    }
    let page = seen.overview().await;
    let [task, why, days] = &rows(&page)[0];
    assert_eq!((task.as_str(), days.as_str()), ("dated_target", day_name(2).as_str()));
    assert!(why.starts_with("The feed said no.") && why.contains("Later days are done."), "{why}");
    assert_eq!(listed(&page), ["dated_target"], "one run for the newest day settles the other");

    for (task, days) in [("never_ready", -2), ("odd_root", 40)] {
        seen.ran(Past::new(task, "failed", days, 5)).await;
        let far = rows(&seen.overview().await).into_iter().find(|[name, ..]| name == task).expect(task);
        let date = utc_today().saturating_sub(jiff::Span::new().days(days));
        let said = if days > 14 { date.to_string() } else { date.strftime("%a %-d").to_string() };
        assert_eq!(far[2], said, "the day of a task's latest run counts, however far it is");
    }
}

#[tokio::test]
async fn only_what_left_its_work_not_done_is_listed() {
    let seen = Seen::fresh().await;
    let skipped = Past { skipped_because: Some("need_not_met"), ..Past::new("dated_target", "skipped", 0, 9) };
    seen.ran(skipped.because("Skipped: dated_parent has not succeeded for that day.")).await;
    seen.ran(Past { skipped_because: Some("date_off"), ..Past::new("odd_root", "skipped", 0, 9) }).await;
    seen.ran(Past { dry_run: true, ..Past::new("panics", "failed", 0, 9) }).await;
    seen.ran(Past { expired_quietly: true, ..Past::new("starts_by_midnight_quietly", "expired", 0, 9) }).await;
    seen.ran(Past::new("never_ready", "expired", 0, 9).because("Expired: due at 09:00, not started by 10:00.")).await;
    let (marked, _) = seen.ran(Past::new("starts_by_midnight", "failed", 0, 120)).await;
    support::sql(
        &seen.database,
        "UPDATE downbeat.run SET status = 'succeeded', marked_by = 'asha@example.com', marked_at = now() - interval '1 hour'
          WHERE run_id = $1",
        marked,
    )
    .await;
    let cancelled = Past::new("follows_by_midnight", "cancelled", 0, 9).because("Cancelled by asha@example.com.");
    seen.ran(cancelled).await;

    let page = seen.overview().await;
    let said: Vec<String> = rows(&page).into_iter().map(|[task, why, _]| format!("{task}: {why}")).collect();
    assert!(said.iter().any(|row| row.starts_with("dated_target: Skipped: dated_parent has not")), "{said:?}");
    assert!(said.iter().any(|row| row.starts_with("never_ready: Expired: due at 09:00")), "{said:?}");
    let last = said.last().unwrap();
    assert!(last.starts_with("follows_by_midnight: Cancelled by asha@example.com. Not counted."), "{said:?}");
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(page.text("heading").unwrap().starts_with("2 of "), "a cancelled one is not counted");
    assert!(page.attribute("[data-test=not-done-task]:last-child [data-test=retry]", "href").is_none());
}

#[tokio::test]
async fn work_for_a_day_long_ago_that_failed_lately_is_listed() {
    let seen = Seen::fresh().await;
    let long_ago = |days: i32| utc_today().saturating_sub(jiff::Span::new().days(days)).to_string();
    seen.ran(Past::new("dated_target", "failed", 40, 60)).await;
    seen.ran(Past::new("dated_target", "failed", 41, 50)).await;
    seen.ran(Past::new("dated_target", "succeeded", 41, 40)).await;
    seen.ran(Past::new("dated_target", "succeeded", 0, 30)).await;
    let [task, _, days] = &rows(&seen.overview().await)[0];
    assert_eq!((task.as_str(), days), ("dated_target", &long_ago(40)), "though its latest run is for today");
}

#[tokio::test]
async fn a_day_whose_work_was_done_before_a_run_found_nothing_to_do_settles_an_earlier_one() {
    let seen = Seen::fresh().await;
    seen.ran(Past::new("keeps_three", "failed", 2, 2880)).await;
    seen.ran(Past { skipped_because: Some("date_off"), ..Past::new("keeps_three", "skipped", 1, 1400) }).await;
    assert_eq!(listed(&seen.overview().await), ["keeps_three"], "a skip alone does no work");
    seen.ran(Past::new("keeps_three", "succeeded", 1, 1440)).await;
    assert!(listed(&seen.overview().await).is_empty());
}

#[tokio::test]
async fn marking_an_earlier_run_settles_its_day_when_it_came_after_the_last_failure() {
    let seen = Seen::fresh().await;
    let (earlier, _) = seen.ran(Past::new("dated_target", "failed", 0, 60)).await;
    seen.ran(Past::new("dated_target", "failed", 0, 30)).await;
    let mark = "UPDATE downbeat.run SET status = 'succeeded', marked_by = 'asha@example.com',
                       marked_at = now() - interval '40 minutes' WHERE run_id = $1";
    support::sql(&seen.database, mark, earlier).await;
    assert_eq!(listed(&seen.overview().await), ["dated_target"], "it failed again since");
    let later = "UPDATE downbeat.run SET marked_at = now() - interval '10 minutes' WHERE run_id = $1";
    support::sql(&seen.database, later, earlier).await;
    let page = seen.overview().await;
    assert!(page.text("heading").unwrap().starts_with("Everything due is done"), "{:?}", page.text("heading"));
}

#[tokio::test]
async fn only_what_was_not_done_is_put_right() {
    let seen = Seen::fresh().await;
    let by_person = "UPDATE downbeat.run SET started_by = 'person', actor = 'asha@example.com' WHERE run_id = $1";
    seen.ran(Past::new("dated_target", "failed", 0, 60)).await;
    seen.ran(Past::new("dated_target", "succeeded", 0, 30)).await;
    let (again, _) = seen.ran(Past::new("dated_target", "succeeded", 0, 2)).await;
    support::sql(&seen.database, by_person, again).await;
    assert!(listed(&seen.overview().await).is_empty(), "it was done before the person ran it again");
    let (_, chain) = seen.ran(Past::new("odd_root", "failed", 0, 60)).await;
    seen.ran(Past::new("odd_root", "succeeded", 0, 30)).await;
    seen.ran(Past { retry: Some((chain, PERSON)), ..Past::new("odd_root", "succeeded", 0, 2) }).await;
    assert!(listed(&seen.overview().await).is_empty(), "nor does a retry of the one that failed before that");

    // A linked run that is retried stays a linked one.
    let skipped = Past { skipped_because: Some("need_not_met"), ..Past::new("odd_follower", "skipped", 0, 60) };
    let (_, chain) = seen.ran(skipped).await;
    let retry = Past { retry: Some((chain, PERSON)), ..Past::new("odd_follower", "succeeded", 0, 2) };
    let (retried, _) = seen.ran(retry).await;
    support::sql(&seen.database, "UPDATE downbeat.run SET started_by = 'link' WHERE run_id = $1", retried).await;
    let [task, why, _] = &rows(&seen.overview().await)[0];
    assert_eq!(task, "odd_follower");
    assert!(why.starts_with("Put right by your run at "), "{why}");
}

#[tokio::test]
async fn a_start_no_server_made_is_found() {
    let seen = Seen::fresh().await;
    let yesterday = utc_today().yesterday().unwrap();
    let due = support::utc_at(yesterday, jiff::civil::time(9, 0, 0, 0));
    for quiet in [true, false] {
        assert!(rows(&seen.overview().await).is_empty(), "missing a routine start is no trouble");
        seen.dropped_as("report", due, due, quiet).await;
    }
    execute(
        &seen.database,
        "INSERT INTO downbeat.audit (actor, action, detail)
         SELECT 'server', 'event', detail || '{\"quiet\": true}' FROM downbeat.audit, generate_series(1, 600)
          WHERE detail->>'quiet' = 'false'",
    )
    .await;
    let page = seen.overview().await;
    let [task, why, _] = &rows(&page)[0];
    assert_eq!(task, "report", "however many routine ones came after it");
    assert!(why.starts_with("No server started it at "), "{why}");
    let start = page.attribute("[data-test=not-done-task] [data-test=start]", "href");
    assert_eq!(start, Some(format!("/tasks/report/start?for_date={yesterday}&schedule=report")));
    // The form it leads to is filled in.
    assert_eq!(seen.console.page(&start.unwrap()).await.status, 200);

    // What is on record stands when the schedule has changed since: it has no start at ten.
    execute(
        &seen.database,
        "UPDATE downbeat.audit SET detail = detail || jsonb_build_object('first', (detail->>'first')::timestamptz + interval '1 hour',
                                                                         'last', (detail->>'last')::timestamptz + interval '1 hour')",
    )
    .await;
    assert!(rows(&seen.overview().await)[0][1].contains("10:00"), "{:?}", rows(&seen.overview().await));
    support::schedules::turn_off(&seen.database.pool, "report", &[yesterday]).await;
    assert!(rows(&seen.overview().await).is_empty(), "a person turned that day off");
}

#[tokio::test]
async fn a_start_on_record_stands_for_its_day_when_the_schedule_has_moved() {
    let seen = Seen::fresh().await;
    // It once started at eight only: from then on it starts at nine and at five.
    let eight = |days: i32| {
        support::utc_at(utc_today().saturating_sub(jiff::Span::new().days(days)), jiff::civil::time(8, 0, 0, 0))
    };
    seen.dropped("report", eight(3), eight(2)).await;
    let page = seen.overview().await;
    let [task, why, days] = &rows(&page)[0];
    assert_eq!((task.as_str(), why.contains("08:00")), ("report", true), "the last is on record: {why}");
    assert!(days.starts_with(&format!("Since {}", day_name(3))), "both days are missing: {days}");

    let lately = Timestamp::now() - jiff::SignedDuration::from_hours(2);
    seen.dropped("report", lately, lately).await;
    let half_hour = lately.as_second().div_euclid(1800) * 1800;
    let day = Timestamp::from_second(half_hour).unwrap().in_tz("UTC").unwrap().date();
    let link = seen.overview().await.attribute(&format!("#half-hour-{half_hour}"), "href");
    assert_eq!(link, Some(format!("/calendar?date={day}")), "its bar has no runs to lead to");
}

#[tokio::test]
async fn tasks_that_failed_together_are_one_row() {
    let seen = Seen::fresh().await;
    let failed = [("dated_target", 20), ("odd_root", 16), ("never_ready", 12)];
    for (task, ended) in failed {
        seen.ran(Past::new(task, "failed", 0, ended)).await;
    }
    seen.ran(Past::new("starts_by_midnight", "failed", 0, 14).because("Failed: another reason.")).await;
    let page = seen.overview().await;
    let group = page.text("group").unwrap();
    assert!(group.starts_with("3 tasks failed between "), "{group}");
    assert_eq!(listed(&page), ["starts_by_midnight"], "one with another reason stands alone");
    assert!(page.text("heading").unwrap().starts_with("4 of "));
}

#[tokio::test]
async fn overdue_blocked_paused_and_running_tasks_are_shown() {
    let seen = Seen::fresh().await;
    let database = &seen.database;
    support::seed_queued(database, "echo", 1).await;
    support::start_first_runs(database, 1).await;
    seen.ran(Past::new("expected_often", "succeeded", 0, 60)).await;
    seen.blocked("dated").await;
    for (kind, name) in [(PauseKind::Task, "echo"), (PauseKind::Schedule, "report"), (PauseKind::Queue, "quick")] {
        seen.rpc.pause_until_resumed(kind, name, "maintenance").await;
    }

    let page = seen.overview().await;
    assert_eq!(page.text("running-count").as_deref(), Some("1 running"));
    assert_eq!(page.attribute("#running-count", "href").as_deref(), Some("/runs?status=running"));
    let found = rows(&page);
    let why = |task: &str| found.iter().find(|[name, ..]| name == task).map(|[_, why, _]| why.clone()).unwrap();
    assert!(why("dated").starts_with("Its schedule cannot start it: the rule failed."), "{found:?}");
    assert!(why("expected_often").starts_with("Overdue: it should succeed every 2s."), "{found:?}");
    let running = page.text("running-row").unwrap();
    assert!(running.contains("echo") && running.contains("For today."), "{running}");
    let paused = page.texts("paused-row");
    assert_eq!(paused.len(), 3, "{paused:?}");
    assert!(paused.iter().all(|row| row.contains("Paused by local until resumed: maintenance")), "{paused:?}");
    assert_eq!(page.attribute("#paused-schedule-report", "href").as_deref(), Some("/tasks/report"));
    assert_eq!(page.attribute("#paused-queue-quick", "href").as_deref(), Some("/queues"));
    let resumed = seen.console.act("/pauses/task/echo/resume", &[]).await;
    assert_eq!(resumed.status, 200);
    assert_eq!(seen.overview().await.texts("paused-row").len(), 2);

    execute(
        database,
        "INSERT INTO downbeat.pause (kind, name, paused_by, note) SELECT 'task', 'many_' || n, 'x', 'x' FROM generate_series(1, 50) n",
    )
    .await;
    let page = seen.overview().await;
    assert!(page.attribute("#resume-task-many_1", "data-test").is_none(), "no task has that name any more");
    assert!(page.text("paused").unwrap().starts_with("Paused50+"), "{:?}", page.text("paused"));
}

#[tokio::test]
async fn an_overdue_task_is_offered_to_be_started_until_a_run_that_is_not_a_backfills() {
    let seen = Seen::fresh().await;
    seen.ran(Past::new("expected_often", "succeeded", 0, 60)).await;
    let start = "[data-test=not-done-task] [data-test=start]";
    assert!(seen.overview().await.attribute(start, "href").is_some());
    let (run, chain) = seen.ran(Past::new("expected_often", "succeeded", 40, 1)).await;
    support::sql(&seen.database, in_search::RUNS_NOW, run).await;
    let page = seen.overview().await;
    assert!(page.text("under-way").unwrap().starts_with("running "), "{:?}", page.text("not-done"));
    assert!(page.attribute(start, "href").is_none());

    // A backfill fills in old days and never makes up for being overdue.
    support::sql(
        &seen.database,
        "WITH b AS (INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by)
                    VALUES ('expected_often', '2026-01-01', '2026-01-02', '2026-01-01', 'local') RETURNING backfill_id)
         UPDATE downbeat.chain SET backfill_id = b.backfill_id FROM b WHERE chain_id = $1",
        chain,
    )
    .await;
    let page = seen.overview().await;
    assert!(page.text("under-way").is_none() && page.attribute(start, "href").is_some(), "{:?}", page.text("not-done"));
    assert!(rows(&page)[0][1].starts_with("Overdue: "), "{:?}", rows(&page));
}

#[tokio::test]
async fn a_queue_whose_runs_wait_long_for_a_slot_is_listed() {
    let seen = Seen::fresh().await;
    support::seed_queued(&seen.database, "echo", 1).await;
    assert!(seen.overview().await.text("waiting-queue").is_none(), "it has only just begun to wait");
    execute(&seen.database, "UPDATE downbeat.run SET run_at = now() - interval '2 hours'").await;
    let row = seen.overview().await.text("waiting-queue").unwrap();
    assert!(row.contains("queue default") && row.contains("1 run waits."), "{row}");
}

#[tokio::test]
async fn trouble_that_was_put_right_is_worth_improving_when_it_is_common() {
    let seen = Seen::fresh().await;
    for days in 1..=3 {
        let ended = days * 1440;
        seen.ran(Past::new("dated_target", "failed", days, ended + 5)).await;
        seen.ran(Past::new("dated_target", "succeeded", days, ended)).await;
        seen.ran(Past { failures: 1, ..Past::new("odd_root", "succeeded", days, ended) }).await;
    }
    seen.ran(Past { failures: 1, ..Past::new("never_ready", "succeeded", 1, 1440) }).await;
    let page = seen.overview().await;
    let why = super::calendar::texts(&page, "[data-test=improve-row] [data-test=why]");
    assert_eq!(
        why,
        [
            "Had failed runs on 3 of 3 days. The feed said no. 3 of 6 runs failed.",
            "Needed a retry on 3 of 3 days. A try failed on 3 of 3 runs."
        ]
    );
    let says = "2 tasks are worth improving: the worst, dated_target, had failed runs on 3 of 3 days. \
                1 other had trouble on a day or two.";
    assert_eq!(page.text("worth").as_deref(), Some(says));
    assert_eq!(page.text("others").as_deref(), Some("1 other had trouble on a day or two and recovered: never_ready"));
    let is_open = |page: &Page| page.attribute("details:has(> #worth)", "open").is_some();
    assert!(is_open(&page), "there is nothing else to do");
    let day = utc_today().yesterday().unwrap();
    let link = page.attribute(&format!("#day-dated_target-{day}"), "href");
    assert_eq!(link, Some(format!("/runs?task=dated_target&for_date={day}")));
    let runs = seen.console.page(&link.unwrap()).await;
    assert_eq!(runs.texts("run-row").len(), 2, "a bar leads to the runs it counts");

    seen.ran(Past::new("starts_by_midnight", "failed", 0, 4)).await;
    assert!(!is_open(&seen.overview().await), "what is not done comes first");
}

#[tokio::test]
async fn the_report_leads_to_the_overview() {
    let seen = Seen::fresh().await;
    let old = seen.console.get("/report").await;
    assert_eq!((old.status, old.headers["location"].to_str().unwrap()), (303, "/"));
}
