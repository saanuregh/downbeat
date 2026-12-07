//! The overview, jobs and job screens of the console, read and used as a person does in `DOWNBEAT_LOCAL`
//! mode: each renders, its live section answers an htmx refresh with the page alone, and each
//! action (start, run a schedule now, pause and resume a job or a schedule, backfill) previews
//! what it would do without writing anything, then on confirm applies as the person and moves on.

use crate::support;

use chrono::{Datelike, Days, NaiveDate, Utc, Weekday};
use sqlx::PgPool;
use support::console::Page;
use support::{Console, Database, local_console};
use uuid::Uuid;

/// Every run of `job`, queued, running or finished: its id, how it was started, and by whom.
async fn runs_of(pool: &PgPool, job: &str) -> Vec<(Uuid, String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT run_id, started_by, actor, schedule FROM downbeat.run WHERE job_name = $1 AND started_by = 'person'
         UNION ALL
         SELECT run_id, started_by, actor, schedule FROM downbeat.run_history WHERE job_name = $1 AND started_by = 'person'",
    )
    .bind(job)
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

/// A page as htmx asks for it to refresh a live section.
async fn refresh(console: &Console, path: &str) -> String {
    let response = reqwest::Client::new()
        .get(format!("{}{path}", console.base))
        .header("HX-Request", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{path}");
    response.text().await.unwrap()
}

/// The latest weekday before today, which `dated`'s weekdays rule has as one of its dates.
fn a_recent_weekday() -> NaiveDate {
    let mut day = Utc::now().date_naive() - Days::new(1);
    while matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
        day = day - Days::new(1);
    }
    day
}

#[tokio::test]
async fn the_screens_render_and_a_live_section_answers_a_refresh_with_the_page_alone() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;
    // No worker serves the `quick` queue, so this run stays queued and the screens stay live.
    console.act("/jobs/on_its_own_queue/start", &[("input.text", "waits")]).await;

    let overview = console.page("/").await;
    assert_eq!(overview.text("heading").as_deref(), Some("Overview"));
    assert_eq!(overview.text("queued-count").as_deref(), Some("1"), "the run waiting on `quick`");
    let queued = overview.attribute("[data-test=queued-count]", "href");
    assert_eq!(queued.as_deref(), Some("/runs?status=queued"), "a count leads to what it counts");
    assert_eq!(overview.text("live").as_deref(), Some("· live"));
    assert_eq!(overview.attribute("#overview", "hx-trigger").as_deref(), Some("every 5s"));
    assert_eq!(overview.text("paused").as_deref(), Some("Nothing is paused."));

    let fragment = refresh(&console, "/").await;
    assert!(fragment.contains(r#"id="overview""#), "the refresh holds the live section:\n{fragment}");
    assert!(!fragment.contains("<html") && !fragment.contains("data-test=\"sections\""), "without the frame");

    let jobs = console.page("/jobs").await;
    assert!(jobs.texts("job-name").len() > 10, "every job of the test product");
    let found = console.page("/jobs?find=OWN_QUEUE").await;
    assert_eq!(found.texts("job-name"), ["on_its_own_queue"], "found by name, ignoring case");
    assert_eq!(console.page("/jobs?find=nothing-like-this").await.text("jobs").as_deref(), Some("No jobs match."));

    let job = console.page("/jobs/on_its_own_queue").await;
    assert_eq!(job.text("heading").as_deref(), Some("on_its_own_queue"));
    assert!(job.text("subtitle").unwrap().starts_with("Function job on queue quick"), "{:?}", job.text("subtitle"));
    assert_eq!(job.texts("started-by"), ["local@localhost"]);
    assert_eq!(job.attribute("#job-activity", "hx-get").as_deref(), Some("/jobs/on_its_own_queue"));
    let start = job.attribute("#job-activity [data-test=start]", "id");
    assert_eq!(start.as_deref(), Some("start"), "an id lets htmx keep the button focused across a refresh");
    let fragment = refresh(&console, "/jobs/on_its_own_queue").await;
    assert!(fragment.contains(r#"id="job-activity""#) && !fragment.contains("<html"), "{fragment}");

    let idle = console.page("/jobs/echo").await;
    assert_eq!(idle.text("runs-table").as_deref(), Some("No runs yet."));
    assert_eq!(idle.attribute("#job-activity", "hx-get"), None, "nothing unfinished, so no refresh");
    assert_eq!(console.get("/jobs/no_such_job").await.status, 404);
}

#[tokio::test]
async fn a_person_starts_a_job_from_its_input_form_and_the_run_names_them() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;

    let form = console.page("/jobs/echo/start").await;
    assert_eq!(form.attribute("[data-test=\"input-text\"]", "name").as_deref(), Some("input.text"));

    let preview = console.preview("/jobs/echo/start", &[("input.text", "hello")]).await;
    assert_eq!(preview.status, 200, "{}", preview.html.html());
    assert!(effects(&preview).contains("Would create a run of echo on queue default."), "{}", effects(&preview));
    assert!(runs_of(&database.pool, "echo").await.is_empty(), "a preview starts nothing");

    let run = console.act("/jobs/echo/start", &[("input.text", "hello")]).await;
    assert_eq!(run.status, 200, "the started run's page");
    let runs = runs_of(&database.pool, "echo").await;
    assert_eq!(runs.len(), 1);
    let (id, started_by, actor, _) = &runs[0];
    assert_eq!(started_by, "person", "a start from the console is a person's");
    assert_eq!(actor.as_deref(), Some("local@localhost"));
    let id_text = id.to_string();
    let heading = run.text("heading").unwrap_or_default();
    assert!(heading.ends_with(&id_text[id_text.len() - 8..]), "the browser is sent on to the run: {heading}");
    let input: serde_json::Value =
        sqlx::query_scalar("SELECT input FROM downbeat.run_history WHERE run_id = $1 UNION ALL SELECT input FROM downbeat.run WHERE run_id = $1")
            .bind(id)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(input, serde_json::json!({ "text": "hello" }));

    // The form fills from the job's last finished run.
    support::finished(&database.pool, *id, support::SOON).await;
    let again = console.page("/jobs/echo/start").await;
    assert_eq!(again.text("filled-from").as_deref(), Some("Filled in from the last run."));
    assert_eq!(again.attribute("[data-test=\"input-text\"]", "value").as_deref(), Some("hello"));
}

#[tokio::test]
async fn a_start_for_a_date_it_cannot_read_shows_the_form_again_with_the_error() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;
    let form = console.page("/jobs/dated/start").await;
    assert!(form.attribute("[data-test=\"for-date\"]", "value").is_some_and(|date| !date.is_empty()), "prefilled");

    let refused = console.preview("/jobs/dated/start", &[("for_date", "the 5th")]).await;
    assert_eq!(refused.status, 422);
    assert_eq!(refused.text("field-error").as_deref(), Some("A date as YYYY-MM-DD."));
    assert_eq!(refused.attribute("[data-test=\"for-date\"]", "value").as_deref(), Some("the 5th"), "kept as written");

    let day = a_recent_weekday().to_string();
    let preview = console.preview("/jobs/dated/start", &[("for_date", &day)]).await;
    assert!(effects(&preview).contains(&format!("Would run dated for {day}.")), "{}", effects(&preview));
    assert!(runs_of(&database.pool, "dated").await.is_empty(), "a preview starts nothing");
}

#[tokio::test]
async fn a_schedule_runs_now_from_the_jobs_page() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;
    let job = console.page("/jobs/report").await;
    let schedule = job.text("schedule-name").expect("report has a schedule");
    let path = format!("/jobs/report/schedules/{schedule}/run-now");

    let preview = console.preview(&path, &[]).await;
    assert_eq!(preview.status, 200, "{}", preview.html.html());
    assert!(effects(&preview).contains("Would create a run of report"), "{}", effects(&preview));
    assert!(runs_of(&database.pool, "report").await.is_empty(), "a preview starts nothing");

    console.act(&path, &[]).await;
    let runs = runs_of(&database.pool, "report").await;
    assert_eq!(runs.len(), 1);
    let (_, started_by, actor, from) = &runs[0];
    assert_eq!((started_by.as_str(), actor.as_deref()), ("person", Some("local@localhost")));
    assert_eq!(from.as_deref(), Some(schedule.as_str()), "the run names its schedule");
}

#[tokio::test]
async fn a_job_and_a_schedule_are_paused_and_resumed_after_a_preview() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;
    let pause = [("note", "disk maintenance"), ("until_resumed", "true")];

    assert_eq!(
        console.page("/jobs/echo/pause").await.attribute("[data-test=\"note\"]", "name").as_deref(),
        Some("note")
    );
    let preview = console.preview("/jobs/echo/pause", &pause).await;
    assert!(effects(&preview).starts_with("Would hold every run of echo"), "{}", effects(&preview));
    assert_eq!(pause_count(&database.pool).await, 0, "a preview pauses nothing");
    let without_note = console.preview("/jobs/echo/pause", &[("until_resumed", "true")]).await;
    assert_eq!(without_note.status, 400);
    assert_eq!(
        without_note.text("refused").as_deref().map(|text| text.starts_with("A pause needs a note")),
        Some(true)
    );

    let job = console.act("/jobs/echo/pause", &pause).await;
    assert_eq!(job.text("heading").as_deref(), Some("echo"), "back on the job's page");
    assert!(job.text("paused").unwrap().contains("disk maintenance"));
    assert_eq!(console.page("/").await.text("paused-count").as_deref(), Some("1"));

    let confirm = console.preview("/jobs/echo/resume", &[]).await;
    assert!(effects(&confirm).starts_with("Would resume job echo"), "{}", effects(&confirm));
    assert_eq!(pause_count(&database.pool).await, 1, "the confirm step resumes nothing");
    let job = console.act("/jobs/echo/resume", &[]).await;
    assert_eq!(job.text("paused"), None);

    let schedule = console.page("/jobs/report").await.text("schedule-name").expect("report has a schedule");
    let at = format!("/jobs/report/schedules/{schedule}");
    let preview =
        console.preview(&format!("{at}/pause"), &[("note", "quiet week"), ("until", "2099-01-01T09:00")]).await;
    assert!(
        effects(&preview).starts_with(&format!("Would stop schedule {schedule} creating runs")),
        "{}",
        effects(&preview)
    );
    let job = console.act(&format!("{at}/pause"), &[("note", "quiet week"), ("until", "2099-01-01T09:00")]).await;
    assert_eq!(job.text("schedule-paused").as_deref(), Some("paused"));
    let until: chrono::DateTime<Utc> = sqlx::query_scalar("SELECT until FROM downbeat.pause WHERE kind = 'schedule'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(until.to_rfc3339(), "2099-01-01T09:00:00+00:00", "read in the definition's zone, UTC here");
    console.act(&format!("{at}/resume"), &[]).await;
    assert_eq!(pause_count(&database.pool).await, 0);

    let person = "local@localhost".to_owned();
    assert_eq!(
        audit(&database.pool).await,
        [
            ("pause job".to_owned(), person.clone()),
            ("resume job".to_owned(), person.clone()),
            ("pause schedule".to_owned(), person.clone()),
            ("resume schedule".to_owned(), person),
        ]
    );
}

#[tokio::test]
async fn a_backfill_is_previewed_then_started_by_the_person() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;
    let last = a_recent_weekday();
    let first = last - Days::new(6);
    let (from, to) = (first.to_string(), last.to_string());
    let range = [("from", from.as_str()), ("to", to.as_str())];

    console.page("/jobs/dated/backfill").await;
    let missing = console.preview("/jobs/dated/backfill", &[("from", &from)]).await;
    assert_eq!(missing.status, 422);
    assert_eq!(missing.texts("field-error"), ["Required."], "the last date");

    let preview = console.preview("/jobs/dated/backfill", &range).await;
    assert_eq!(
        effects(&preview),
        format!("Would run dated for each of its dates from {from} to {to}, one date at a time.")
    );
    let backfills = || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM downbeat.backfill").fetch_one(&database.pool);
    assert_eq!(backfills().await.unwrap(), 0, "a preview starts nothing");

    let job = console.act("/jobs/dated/backfill", &range).await;
    assert_eq!(job.text("heading").as_deref(), Some("dated"), "back on the job's page");
    assert_eq!(job.texts("backfill-row").len(), 1);
    let by: String =
        sqlx::query_scalar("SELECT created_by FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    assert_eq!(by, "local@localhost");
    assert_eq!(audit(&database.pool).await, [("start_backfill".to_owned(), "local@localhost".to_owned())]);
    assert!(console.page("/jobs/echo").await.text("backfill").is_none(), "an undated job offers no backfill");

    let runs = "SELECT run_id FROM downbeat.run WHERE job_name = 'dated' \
                UNION ALL SELECT run_id FROM downbeat.run_history WHERE job_name = 'dated'";
    support::eventually(&database.pool, &format!("SELECT EXISTS ({runs})"), support::SOON).await;
    let run: Uuid = sqlx::query_scalar(runs).fetch_one(&database.pool).await.unwrap();
    let backfill: i64 =
        sqlx::query_scalar("SELECT backfill_id FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    let page = console.page(&format!("/runs/{run}")).await;
    assert_eq!(page.text("Started by"), Some(format!("local@localhost, backfill {backfill}")), "names the backfill");
}
