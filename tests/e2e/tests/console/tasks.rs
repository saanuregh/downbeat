//! The overview, tasks and task screens of the console, read and used as a person does in `DOWNBEAT_LOCAL`
//! mode: each renders, its live section answers a partial refresh with the page alone, and each
//! action (start, run a schedule now, pause and resume a task or a schedule, backfill) previews
//! what it would do without writing anything, then on confirm applies as the person and moves on.

use crate::support;

use jiff::Span;
use jiff::civil::{Date, Weekday};
use sqlx::PgPool;
use support::console::Page;
use support::{Console, Database, Ended, ended_yesterday, fresh_local_console, utc_today};
use uuid::Uuid;

/// Every run of `task`, queued, running or finished: its id, how it was started, and by whom.
async fn runs_of(pool: &PgPool, task: &str) -> Vec<(Uuid, String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT run_id, started_by, actor, schedule FROM downbeat.run WHERE task_name = $1 AND started_by = 'person'",
    )
    .bind(task)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The audit's actions and actors, oldest first.
async fn audit(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT concat_ws(' ', action, detail->>'kind'), actor FROM downbeat.audit ORDER BY audit_id")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn pause_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.pause").fetch_one(pool).await.unwrap()
}

/// The effects a preview lists.
fn effects(page: &Page) -> String {
    page.text("effects").unwrap_or_else(|| panic!("a preview lists its effects:\n{}", page.html.html()))
}

/// A page as `live.js` asks for it to refresh a live section.
async fn refresh(console: &Console, path: &str) -> String {
    let response = console.refresh(path).await;
    assert_eq!(response.status(), 200, "{path}");
    response.text().await.unwrap()
}

/// The latest weekday before today, which `dated`'s weekdays rule has as one of its dates.
fn a_recent_weekday() -> Date {
    let mut day = utc_today().yesterday().unwrap();
    while matches!(day.weekday(), Weekday::Saturday | Weekday::Sunday) {
        day = day.yesterday().unwrap();
    }
    day
}

#[tokio::test]
async fn the_screens_render_and_a_live_section_answers_a_refresh_with_the_page_alone() {
    let (_database, _app, console) = fresh_local_console().await;
    // No worker serves the `quick` queue, so this run stays queued and the screens stay live.
    console.act("/tasks/on_its_own_queue/start", &[("input.text", "waits")]).await;

    let overview = console.page("/").await;
    assert_eq!(overview.text("heading").as_deref(), Some("Overview"));
    assert_eq!(overview.text("queued-count").as_deref(), Some("1"), "the run waiting on `quick`");
    let queued = overview.attribute("[data-test=queued-count]", "href");
    assert_eq!(queued.as_deref(), Some("/runs?status=queued"), "a count leads to what it counts");
    assert_eq!(overview.attribute("#overview", "data-live-url").as_deref(), Some("/"));
    assert_eq!(overview.text("paused").as_deref(), Some("Nothing is paused."));

    let fragment = refresh(&console, "/").await;
    assert!(fragment.contains(r#"id="overview""#), "the refresh holds the live section:\n{fragment}");
    assert!(!fragment.contains("<html") && !fragment.contains("data-test=\"sections\""), "without the frame");

    let tasks = console.page("/tasks").await;
    assert!(tasks.texts("task-name").len() > 10, "every task of the test product");
    let found = console.page("/tasks?find=OWN_QUEUE").await;
    assert_eq!(found.texts("task-name"), ["on_its_own_queue"], "found by name, ignoring case");
    let nothing = console.page("/tasks?find=nothing-like-this").await.text("tasks").unwrap();
    assert!(nothing.starts_with("No tasks match. Find looks at names of tasks, "), "{nothing}");

    let task = console.page("/tasks/on_its_own_queue").await;
    assert_eq!(task.text("heading").as_deref(), Some("on_its_own_queue"));
    assert_eq!(task.text("queue").as_deref(), Some("quick"));
    assert_eq!(task.text("facts").as_deref(), Some("in links after a task"));
    assert_eq!(task.texts("started-by"), ["local@localhost"]);
    assert_eq!(task.attribute("#task", "data-live-url").as_deref(), Some("/tasks/on_its_own_queue"));
    let start = task.attribute("#task [data-test=start]", "id");
    assert_eq!(start.as_deref(), Some("start"), "an id lets live.js keep the button focused across a refresh");
    let fragment = refresh(&console, "/tasks/on_its_own_queue").await;
    assert!(fragment.contains(r#"id="task""#) && !fragment.contains("<html"), "{fragment}");

    let idle = console.page("/tasks/echo").await;
    assert_eq!(idle.text("runs-table").as_deref(), Some("No runs yet."));
    let idle_url = idle.attribute("#task", "data-live-url");
    assert_eq!(idle_url.as_deref(), Some("/tasks/echo"), "an idle page refreshes too, to show new work");
    for (path, section) in
        [("/tasks", "tasks-list"), ("/pipelines", "pipelines-list"), ("/pipelines/basics", "pipeline")]
    {
        let page = console.page(path).await;
        assert_eq!(page.attribute(&format!("#{section}"), "data-live-url").as_deref(), Some(path));
    }
    assert_eq!(console.get("/tasks/no_such_task").await.status, 404);
}

#[tokio::test]
async fn the_overview_shows_counts_attention_failing_schedules_running_overdue_and_pauses() {
    let database = Database::fresh().await;
    let rpc = support::rpc::local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);

    let none = console.page("/").await.text("needs-attention");
    assert_eq!(none.as_deref(), Some("No task's last run needs attention."));

    // Seed 1 running run on `default`, 1 queued run on `quick`, 2 needs-attention tasks,
    // 2 failing schedules, 1 overdue task, and 3 active pauses (task, schedule, queue).
    support::seed_queued(&database, "echo", 1).await;
    support::worker_serving(&database).await;
    support::start_first_runs(&database, 1).await;
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
                    VALUES (gen_random_uuid(), 'basics', 'on_its_own_queue') RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, for_date)
         SELECT gen_random_uuid(), 'on_its_own_queue', 'quick', 0, now(), 'client', chain_id, CURRENT_DATE FROM c",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    for ended in [
        Ended::new("shout", "expired"),
        Ended { warned: true, ..Ended::new("echo", "succeeded") },
        Ended { dry_run: true, ..Ended::new("panics", "failed") },
        Ended { expired_quietly: true, ..Ended::new("single", "expired") },
        Ended::new("expected_often", "succeeded"),
    ] {
        ended_yesterday(&database.pool, ended).await;
    }
    for (schedule, task, error) in [("report", "report", "report rule failed"), ("dated", "dated", "dated rule failed")]
    {
        sqlx::query(
            "UPDATE downbeat.schedule_state
                SET watermark = now() - interval '1 hour', next_due_at = now() + interval '1 hour'
              WHERE schedule = $1",
        )
        .bind(schedule)
        .execute(&database.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO downbeat.audit (actor, action, task_name, schedule, detail)
             VALUES ('server', 'event', $1, $2, jsonb_build_object('event', 'schedule_failed', 'error', $3))",
        )
        .bind(task)
        .bind(schedule)
        .bind(error)
        .execute(&database.pool)
        .await
        .unwrap();
    }
    for (kind, name) in [("task", "echo"), ("schedule", "report"), ("queue", "quick")] {
        sqlx::query("INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ($1, $2, 'ops@example.com', 'maintenance')")
            .bind(kind)
            .bind(name)
            .execute(&database.pool)
            .await
            .unwrap();
    }

    let overview = console.page("/").await;

    assert_eq!(overview.text("running-count").as_deref(), Some("1"));
    assert_eq!(overview.text("queued-count").as_deref(), Some("1"));
    assert_eq!(overview.text("needs-attention-count").as_deref(), Some("2"));
    assert_eq!(overview.text("paused-count").as_deref(), Some("3"));

    assert_eq!(
        overview.texts("needs-attention-task"),
        ["echo", "shout"],
        "by name, without a dry run or a quiet expiry"
    );
    assert_eq!(overview.attribute("#needs-attention-count", "href").as_deref(), Some("#needs-attention"));
    assert!(overview.attribute("h2#needs-attention", "id").is_some(), "the count leads to its section");

    let cannot_fire_links: Vec<String> = overview
        .html
        .select(&scraper::Selector::parse(r#"[data-test="cannot-fire"] td a"#).unwrap())
        .map(|el| el.text().collect::<String>().trim().to_owned())
        .collect();
    assert_eq!(cannot_fire_links, ["dated", "report"], "cannot-fire sorted alphabetically by schedule name");
    assert_eq!(overview.attribute("#cannot-fire-dated", "href").as_deref(), Some("/tasks/dated"));
    assert_eq!(overview.attribute("#cannot-fire-report", "href").as_deref(), Some("/tasks/report"));
    let cannot_fire_text = overview.text("cannot-fire").unwrap();
    assert!(cannot_fire_text.contains("dated rule failed"), "{cannot_fire_text}");
    assert!(cannot_fire_text.contains("report rule failed"), "{cannot_fire_text}");

    let running_text = overview.text("running").unwrap();
    assert!(running_text.contains("echo"), "{running_text}");

    assert_eq!(overview.attribute("#overdue-expected_often", "href").as_deref(), Some("/tasks/expected_often"));
    let overdue_text = overview.text("overdue").unwrap();
    assert!(overdue_text.contains("expected_often") && overdue_text.contains("It ended."), "{overdue_text}");

    assert_eq!(overview.attribute(r#"[id="paused-Queue%20quick"]"#, "href").as_deref(), Some("/queues"));
    assert_eq!(
        overview.attribute(r#"[id="paused-Schedule%20report"]"#, "href").as_deref(),
        Some("/tasks/report"),
        "schedule pause links directly to its task"
    );
    assert_eq!(overview.attribute(r#"[id="paused-Task%20echo"]"#, "href").as_deref(), Some("/tasks/echo"));
}

#[tokio::test]
async fn a_person_starts_a_task_from_its_input_form_and_the_run_names_them() {
    let (database, _app, console) = fresh_local_console().await;

    let form = console.page("/tasks/echo/start").await;
    assert_eq!(form.attribute("[data-test=\"input-text\"]", "name").as_deref(), Some("input.text"));

    let preview = console.preview("/tasks/echo/start", &[("input.text", "hello")]).await;
    assert_eq!(preview.status, 200, "{}", preview.html.html());
    assert!(preview.text("plan-row").unwrap().contains("A new run on queue default"), "{}", preview.html.html());
    assert!(runs_of(&database.pool, "echo").await.is_empty(), "a preview starts nothing");

    let run = console.act("/tasks/echo/start", &[("input.text", "hello")]).await;
    assert_eq!(run.status, 200, "the started run's page");
    let runs = runs_of(&database.pool, "echo").await;
    assert_eq!(runs.len(), 1);
    let (id, started_by, actor, _) = &runs[0];
    assert_eq!(started_by, "person", "a start from the console is a person's");
    assert_eq!(actor.as_deref(), Some("local@localhost"));
    let id_text = id.to_string();
    let heading = run.text("heading").unwrap_or_default();
    assert!(heading.contains(&id_text[id_text.len() - 8..]), "the browser is sent on to the run: {heading}");
    let input: serde_json::Value = sqlx::query_scalar("SELECT input FROM downbeat.run WHERE run_id = $1")
        .bind(id)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(input, serde_json::json!({ "text": "hello" }));

    // The form fills from the task's last finished run.
    support::finished(&database.pool, *id, support::SOON).await;
    let again = console.page("/tasks/echo/start").await;
    assert_eq!(again.text("filled-from").as_deref(), Some("Filled in from the last run."));
    assert_eq!(again.attribute("[data-test=\"input-text\"]", "value").as_deref(), Some("hello"));
}

#[tokio::test]
async fn a_start_for_a_date_it_cannot_read_shows_the_form_again_with_the_error() {
    let (database, _app, console) = fresh_local_console().await;
    let form = console.page("/tasks/dated/start").await;
    assert!(form.attribute("[data-test=latest-date]", "checked").is_some(), "the latest date unless asked otherwise");
    let latest = form.text("latest").expect("the latest date is named");
    assert!(latest.ends_with("missing") && latest.contains("20"), "with how it stands: {latest}");
    let preview = console.preview("/tasks/dated/start", &[("date_choice", "latest"), ("for_date", "2020-01-06")]).await;
    assert!(
        preview.text("facts").is_some_and(|facts| !facts.contains("2020-01-06")),
        "a date left in the hidden field is not used"
    );
    let empty = console.preview("/tasks/dated/start", &[("date_choice", "another"), ("for_date", "")]).await;
    assert_eq!((empty.status, empty.text("field-error").as_deref()), (422, Some("A date as YYYY-MM-DD.")));

    let refused = console.preview("/tasks/dated/start", &[("for_date", "the 5th")]).await;
    assert_eq!(refused.status, 422);
    assert_eq!(refused.text("field-error").as_deref(), Some("A date as YYYY-MM-DD."));
    assert_eq!(refused.attribute("[data-test=\"for-date\"]", "value").as_deref(), Some("the 5th"), "kept as written");
    assert!(refused.attribute("[data-test=another-date]", "checked").is_some(), "with its choice, so it shows");

    let day = a_recent_weekday().to_string();
    let preview = console.preview("/tasks/dated/start", &[("for_date", &day)]).await;
    assert_eq!(preview.text("facts"), Some(format!("for {day}")));
    assert!(runs_of(&database.pool, "dated").await.is_empty(), "a preview starts nothing");
}

#[tokio::test]
async fn a_schedule_runs_now_from_the_tasks_page() {
    let (database, _app, console) = fresh_local_console().await;
    let task = console.page("/tasks/report").await;
    let by_people = task.attribute("[data-test=started-by-a-person]", "href");
    assert_eq!(by_people.as_deref(), Some("/runs?task=report&started_by=person"));
    let schedule = task.text("schedule-name").expect("report has a schedule");
    let path = format!("/tasks/report/schedules/{schedule}/run-now");

    let preview = console.preview(&path, &[]).await;
    assert_eq!(preview.status, 200, "{}", preview.html.html());
    assert!(preview.text("plan-row").unwrap().contains("A new run on queue"), "{}", preview.html.html());
    let notes = preview.text("notes").expect("what the schedule brings");
    assert!(notes.contains(&format!("from schedule {schedule}")), "{notes}");
    assert!(runs_of(&database.pool, "report").await.is_empty(), "a preview starts nothing");

    console.act(&path, &[]).await;
    let runs = runs_of(&database.pool, "report").await;
    assert_eq!(runs.len(), 1);
    let (_, started_by, actor, from) = &runs[0];
    assert_eq!((started_by.as_str(), actor.as_deref()), ("person", Some("local@localhost")));
    assert_eq!(from.as_deref(), Some(schedule.as_str()), "the run names its schedule");
}

#[tokio::test]
async fn a_task_and_a_schedule_are_paused_and_resumed_after_a_preview() {
    let (database, _app, console) = fresh_local_console().await;
    let pause = [("note", "disk maintenance"), ("until_resumed", "true")];

    assert_eq!(
        console.page("/pauses/task/echo").await.attribute("[data-test=\"note\"]", "name").as_deref(),
        Some("note")
    );
    let preview = console.preview("/pauses/task/echo", &pause).await;
    assert!(effects(&preview).starts_with("Would hold every run of echo"), "{}", effects(&preview));
    assert_eq!(pause_count(&database.pool).await, 0, "a preview pauses nothing");
    let without_note = console.preview("/pauses/task/echo", &[("until_resumed", "true")]).await;
    assert_eq!(without_note.status, 400);
    assert_eq!(
        without_note.text("refused").as_deref().map(|text| text.starts_with("A pause needs a note")),
        Some(true)
    );

    let task = console.act("/pauses/task/echo", &pause).await;
    assert_eq!(task.text("heading").as_deref(), Some("echo"), "back on the task's page");
    assert!(task.text("paused").unwrap().contains("disk maintenance"));
    assert_eq!(console.page("/").await.text("paused-count").as_deref(), Some("1"));

    let confirm = console.preview("/pauses/task/echo/resume", &[]).await;
    assert!(effects(&confirm).starts_with("Would resume task echo"), "{}", effects(&confirm));
    assert_eq!(pause_count(&database.pool).await, 1, "the confirm step resumes nothing");
    let task = console.act("/pauses/task/echo/resume", &[]).await;
    assert_eq!(task.text("paused"), None);

    let schedule = console.page("/tasks/report").await.text("schedule-name").expect("report has a schedule");
    let at = format!("/pauses/schedule/{schedule}");
    let preview = console.preview(&at, &[("note", "quiet week"), ("until", "2099-01-01T09:00")]).await;
    assert!(
        effects(&preview).starts_with(&format!("Would stop schedule {schedule} creating runs")),
        "{}",
        effects(&preview)
    );
    let task = console.act(&at, &[("note", "quiet week"), ("until", "2099-01-01T09:00")]).await;
    assert_eq!(task.text("schedule-paused").as_deref(), Some("paused"));
    let until: jiff_sqlx::Timestamp = sqlx::query_scalar("SELECT until FROM downbeat.pause WHERE kind = 'schedule'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(until.to_jiff().to_string(), "2099-01-01T09:00:00Z", "read in the definition's zone, UTC here");
    console.act(&format!("{at}/resume"), &[]).await;
    assert_eq!(pause_count(&database.pool).await, 0);

    let person = "local@localhost".to_owned();
    assert_eq!(
        audit(&database.pool).await,
        [
            ("pause task".to_owned(), person.clone()),
            ("resume task".to_owned(), person.clone()),
            ("pause schedule".to_owned(), person.clone()),
            ("resume schedule".to_owned(), person),
        ]
    );
}

#[tokio::test]
async fn a_backfill_is_previewed_then_started_by_the_person() {
    let (database, _app, console) = fresh_local_console().await;
    let last = a_recent_weekday();
    let first = last.checked_sub(Span::new().days(6)).unwrap();
    let (from, to) = (first.to_string(), last.to_string());
    let range = [("from", from.as_str()), ("to", to.as_str())];

    console.page("/tasks/dated/backfill").await;
    let missing = console.preview("/tasks/dated/backfill", &[("from", &from)]).await;
    assert_eq!(missing.status, 422);
    assert_eq!(missing.texts("field-error"), ["Required."], "the last date");

    let preview = console.preview("/tasks/dated/backfill", &range).await;
    assert_eq!(preview.text("facts"), Some(format!("{from} to {to} 5 dates")));
    assert_eq!(preview.texts("verdict"), ["5 run", "5 run"], "dated, and notes_dated after it");
    assert!(preview.text("question").is_none(), "nothing leaves a date not done");
    let backfills = || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM downbeat.backfill").fetch_one(&database.pool);
    assert_eq!(backfills().await.unwrap(), 0, "a preview starts nothing");

    let started = console.act("/tasks/dated/backfill", &range).await;
    assert_eq!(started.text("heading").as_deref(), Some("Backfill 1"), "on to the backfill's page");
    assert_eq!(started.text("facts"), Some(format!("of dated {from} to {to}")));
    let task = console.page("/tasks/dated").await;
    assert_eq!(task.texts("backfill-row").len(), 1);
    assert_eq!(task.attribute("[data-test=backfill-link]", "href").as_deref(), Some("/backfills/1"));
    let by: String =
        sqlx::query_scalar("SELECT created_by FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    assert_eq!(by, "local@localhost");
    assert_eq!(audit(&database.pool).await, [("start_backfill".to_owned(), "local@localhost".to_owned())]);
    assert!(
        console.page("/tasks/echo").await.text("backfill").is_some(),
        "a task whose function takes no date offers a backfill too"
    );

    let runs = "SELECT run_id FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'dated' \
                UNION ALL SELECT run_id FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'dated'";
    support::eventually(&database.pool, &format!("SELECT EXISTS ({runs})"), support::SOON).await;
    let run: Uuid = sqlx::query_scalar(runs).fetch_one(&database.pool).await.unwrap();
    let backfill: i64 =
        sqlx::query_scalar("SELECT backfill_id FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    let page = console.page(&format!("/runs/{run}")).await;
    assert_eq!(page.text("Started by"), Some(format!("local@localhost, backfill {backfill}")), "names the backfill");
    assert_eq!(page.attribute("[data-test=backfill-link]", "href").as_deref(), Some("/backfills/1"));
}

#[tokio::test]
async fn a_running_backfill_is_cancelled_after_a_preview() {
    let (database, _app, console) = fresh_local_console().await;
    // Held, so the backfill stays on its first date.
    console.act("/pauses/task/dated", &[("note", "hold"), ("until_resumed", "true")]).await;
    let last = a_recent_weekday();
    let (from, to) = (last.checked_sub(Span::new().days(6)).unwrap().to_string(), last.to_string());
    let started = console.act("/tasks/dated/backfill", &[("from", &from), ("to", &to)]).await;
    let cancel =
        started.attribute("form:has(> [data-test=cancel-backfill])", "action").expect("a running one is cancelled");
    let state = || sqlx::query_scalar::<_, String>("SELECT state FROM downbeat.backfill").fetch_one(&database.pool);

    let preview = console.preview(&cancel, &[]).await;
    assert_eq!(preview.text("facts"), Some(format!("dated {from} to {to}")));
    assert!(effects(&preview).contains("cancel the date it is running now"), "{}", effects(&preview));
    assert_eq!(state().await.unwrap(), "running", "a preview cancels nothing");

    let ended = console.act(&cancel, &[]).await;
    assert_eq!(ended.text("heading").as_deref(), Some("Backfill 1"), "back on the backfill's page");
    assert!(ended.text("state").unwrap().starts_with("cancelled "), "{:?}", ended.text("state"));
    assert!(ended.text("cancel-backfill").is_none(), "an ended backfill offers no cancel");
    assert_eq!(ended.text("run-again").as_deref(), Some("Run the rest…"));
    let task = console.page("/tasks/dated").await;
    assert!(task.text("backfill-row").unwrap().contains("cancelled"), "{:?}", task.text("backfill-row"));
    assert_eq!(state().await.unwrap(), "cancelled");
    let again = console.preview(&cancel, &[("confirm", "yes")]).await;
    assert_eq!((again.status, again.text("refused").as_deref().is_some()), (409, true));
    assert_eq!(console.preview("/tasks/dated/backfills/999/cancel", &[]).await.status, 404);
    let elsewhere = cancel.replace("/dated/", "/echo/");
    assert_eq!(console.preview(&elsewhere, &[]).await.status, 404, "another task's page does not cancel it");
}

#[tokio::test]
async fn a_task_that_is_off_says_why_and_offers_no_start() {
    let (_database, _app, console) = fresh_local_console().await;

    let task = console.page("/tasks/switched_off").await;
    assert_eq!(task.text("off").as_deref(), Some("off In this deployment: the tests switch it off."));
    for action in ["start", "backfill", "run-now"] {
        assert_eq!(task.text(action), None, "{action} is not offered");
    }
    assert!(task.text("pause").is_some(), "a pause is still offered");
    let list = console.page("/tasks").await;
    assert_eq!(list.text("off-badge").as_deref(), Some("off"), "the Tasks list marks it too");
    let on = console.page("/tasks/echo").await;
    assert_eq!(on.text("off"), None);
    assert!(on.text("start").is_some());
}

#[tokio::test]
async fn a_start_or_backfill_confirmed_twice_makes_one() {
    let (database, _app, console) = fresh_local_console().await;

    let form = console.page("/tasks/echo/start").await;
    let key = form.attribute("input[name=\"start_key\"]", "value").expect("the start form carries a key");
    let fields = [("input.text", "once"), ("start_key", key.as_str())];
    let first = console.act("/tasks/echo/start", &fields).await;
    let again = console.act("/tasks/echo/start", &fields).await;
    assert_eq!(first.text("heading"), again.text("heading"), "the second confirm opens the same run");
    assert_eq!(runs_of(&database.pool, "echo").await.len(), 1, "one run");

    // As going back to the form after its run started, and changing it.
    let changed = [("input.text", "changed"), ("start_key", key.as_str())];
    let refused = console.preview("/tasks/echo/start", &changed).await;
    let says = "This form already started a run. Press Preview again to start another one.";
    assert_eq!((refused.status, refused.text("refused").as_deref()), (409, Some(says)));
    let key = refused.attribute("input[name=\"start_key\"]", "value").expect("the form again carries a key");
    console.act("/tasks/echo/start", &[("input.text", "changed"), ("start_key", &key)]).await;
    assert_eq!(runs_of(&database.pool, "echo").await.len(), 2, "another run");

    let last = a_recent_weekday();
    let (from, to) = (last.checked_sub(Span::new().days(3)).unwrap().to_string(), last.to_string());
    let range = [("from", from.as_str()), ("to", to.as_str())];
    console.act("/tasks/dated/backfill", &range).await;
    let twice = console.preview("/tasks/dated/backfill", &range).await;
    assert_eq!(twice.status, 409, "{}", twice.html.html());
    assert!(twice.text("refused").unwrap().contains("already running"), "{:?}", twice.text("refused"));
    let backfills: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    assert_eq!(backfills, 1);
}

#[tokio::test]
async fn a_refused_start_pause_or_backfill_keeps_what_the_person_typed() {
    let (database, _app, console) = fresh_local_console().await;

    let refused = console.preview("/tasks/echo/start", &[("input.text", "typed by hand"), ("dry_run", "true")]).await;
    assert_eq!(refused.status, 422, "{}", refused.html.html());
    assert!(refused.text("refused").unwrap().contains("does not support dry runs"), "{:?}", refused.text("refused"));
    assert_eq!(refused.attribute("[data-test=\"input-text\"]", "value").as_deref(), Some("typed by hand"));
    assert!(refused.attribute("[data-test=\"start-form\"]", "action").is_some(), "the form again");

    let refused = console.preview("/pauses/task/echo", &[("note", "disk work")]).await;
    assert_eq!(refused.status, 400, "{}", refused.html.html());
    assert!(refused.text("refused").is_some());
    assert_eq!(refused.attribute("[data-test=\"note\"]", "value").as_deref(), Some("disk work"));
    assert!(refused.attribute("[data-test=\"pause-form\"]", "action").is_some(), "the form again");
    assert_eq!(pause_count(&database.pool).await, 0);

    let backwards = [("from", "2030-01-08"), ("to", "2030-01-07"), ("continue_on_failure", "true")];
    let refused = console.preview("/tasks/dated/backfill", &backwards).await;
    assert!(refused.text("refused").is_some());
    let kept =
        |field: &str| refused.attribute(&format!("[data-test=\"backfill-form\"] [data-test=\"{field}\"]"), "value");
    assert_eq!((kept("from").as_deref(), kept("to").as_deref()), (Some("2030-01-08"), Some("2030-01-07")));
    assert!(refused.attribute("input[name=\"continue_on_failure\"]", "checked").is_some());
}

#[tokio::test]
async fn run_now_confirmed_twice_from_one_page_makes_one_run() {
    let (database, _app, console) = fresh_local_console().await;
    let page = console.page("/tasks/report").await;
    let path = format!("/tasks/report/schedules/{}/run-now", page.text("schedule-name").unwrap());
    assert!(page.attribute("input[name=\"start_key\"]", "value").is_none(), "no random token inside live section");
    let preview = console.preview(&path, &[]).await;
    let key = preview.attribute("input[name=\"start_key\"]", "value").expect("the preview's form carries a key");

    console.act(&path, &[("start_key", &key)]).await;
    let [(run, ..)] = runs_of(&database.pool, "report").await[..] else { panic!("one run") };
    support::finished(&database.pool, run, support::SOON).await;
    console.act(&path, &[("start_key", &key)]).await;

    assert_eq!(runs_of(&database.pool, "report").await.len(), 1, "the second confirm starts nothing");
}

#[tokio::test]
async fn task_and_console_security_and_form_edge_cases() {
    let (database, _app, console) = fresh_local_console().await;

    // Task page partial refreshes are byte-identical when nothing changed (no random_token thrash).
    let first = console.refresh("/tasks/report").await.text().await.unwrap();
    let second = console.refresh("/tasks/report").await.text().await.unwrap();
    assert_eq!(first, second, "idle task partial refresh must stay byte-identical");

    // Bogus ?schedule= does not print a false "Filled in" banner.
    let bogus = console.page("/tasks/echo/start?schedule=does_not_exist").await;
    assert_eq!(bogus.text("filled-from"), None);

    // run-now refuses a schedule that belongs to a different task.
    let wrong_task = console.preview("/tasks/echo/schedules/report/run-now", &[]).await;
    assert_eq!(wrong_task.status, 404);

    // A pause left behind by a removed schedule can still be resumed from the console.
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, note, paused_by) VALUES ('schedule', 'removed_sched', 'old', 'alice')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let preview = console.preview("/pauses/schedule/removed_sched/resume", &[]).await;
    assert_eq!(preview.status, 200);
    let resumed = console.act("/pauses/schedule/removed_sched/resume", &[]).await;
    assert_eq!(resumed.status, 200);
    let still_paused: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.pause WHERE kind = 'schedule' AND name = 'removed_sched')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(!still_paused, "removed-schedule pause was cleared");

    // Cross-site POSTs are refused with 403 before form handling, and NUL bytes return 400.
    let csrf = console.csrf().await;
    let http = reqwest::Client::new();
    let cross_site = http
        .post(format!("{}/pauses/task/echo", console.base))
        .header("sec-fetch-site", "cross-site")
        .form(&[("csrf", csrf.as_str()), ("note", "test"), ("until_resumed", "true")])
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), 403);
    assert_eq!(cross_site.headers()["x-frame-options"], "DENY");

    let nul = http
        .post(format!("{}/pauses/task/echo", console.base))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("csrf={csrf}&note=bad%00note&until_resumed=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(nul.status(), 400);
}
