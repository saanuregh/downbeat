//! The console's pipelines, pipeline, queues, report and audit screens, read and used as
//! a person does in `DOWNBEAT_LOCAL` mode: each renders what the server holds, the audit pages by
//! cursor, the queues refresh as a fragment, and each action previews without writing, applies on
//! confirm in the person's name, and shows a refusal.

use crate::support;

use support::{Database, fresh_local_console, local_console, seed_queued, utc_today};

/// The stand-in person `DOWNBEAT_LOCAL` acts as.
const PERSON: &str = "local@localhost";

async fn count(database: &Database, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&database.pool).await.unwrap()
}

/// The newest audit row's actor and action.
async fn last_audit(database: &Database) -> (String, String) {
    sqlx::query_as(
        "SELECT actor, concat_ws(' ', action, detail->>'kind') FROM downbeat.audit ORDER BY audit_id DESC LIMIT 1",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

/// How many rows the tables an action could write hold, to show a preview wrote none.
async fn written(database: &Database) -> (i64, i64, i64) {
    (
        count(database, "SELECT count(*) FROM downbeat.audit").await,
        count(database, "SELECT count(*) FROM downbeat.pause").await,
        count(database, "SELECT count(*) FROM downbeat.schedule_override").await,
    )
}

#[tokio::test]
async fn the_pipelines_show_their_tasks_and_links() {
    let (_database, _app, console) = fresh_local_console().await;

    let list = console.page("/pipelines").await;
    assert!(
        list.texts("name").contains(&"basics".to_owned()),
        "the list names the pipelines: {:?}",
        list.texts("name")
    );

    let basics = console.page("/pipelines/basics").await;
    assert_eq!(basics.text("heading").as_deref(), Some("basics"));
    let tasks = basics.texts("task");
    assert!(!tasks.is_empty(), "the pipeline lists its tasks");
    assert!(basics.text("pipeline-tasks").is_some(), "the tasks are a table, not a drawing");
    assert_eq!(basics.text("chains").as_deref(), Some("No chains yet."));

    let links = console.page("/pipelines/links").await;
    assert!(
        links.texts("link").iter().any(|link| link.starts_with("after")),
        "a linked task names its parents: {:?}",
        links.texts("link")
    );

    assert_eq!(console.get("/pipelines/no_such_pipeline").await.status, 404);
}

#[tokio::test]
async fn the_report_and_audit_render() {
    let (_database, _app, console) = fresh_local_console().await;

    let report = console.page("/report").await;
    assert!(report.text("shown").unwrap().starts_with("0 of "), "no task ran yet: {:?}", report.text("shown"));
    let every = console.page("/report?days=14&all=1").await;
    assert!(!every.texts("report-task").is_empty(), "every task is listed on asking");
    assert_eq!(every.attribute("[data-test=spans] [aria-current]", "href").as_deref(), Some("/report?all=1&days=14"));
    assert!(every.text("failed-yesterday").is_some());
    let expired = every.text("expired-yesterday");
    assert_eq!(expired.as_deref(), Some("No expired run from yesterday that needs attention is in the history."));
    assert_eq!(console.get("/report?days=31").await.status, 400, "the report covers at most 30 days");

    assert_eq!(
        console.page("/audit").await.text("audit").as_deref(),
        Some("Nothing recorded that these filters keep.")
    );
}

#[tokio::test]
async fn the_audit_pages_by_cursor_newest_first() {
    let database = Database::fresh().await;
    sqlx::query(
        "INSERT INTO downbeat.audit (actor, action, detail)
         SELECT 'person' || n, 'pause', jsonb_build_object('kind', 'all', 'note', 'number ' || n) FROM generate_series(1, 60) n",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let (_app, console) = local_console(&database).await;

    let first = console.page("/audit").await;
    let actors = first.texts("actor");
    assert_eq!(actors.len(), 50, "a page holds fifty entries");
    assert_eq!(actors[0], "person60", "newest first");
    assert_eq!(first.text("action").as_deref(), Some("pause"));
    assert_eq!(first.text("detail").as_deref(), Some("kind: all · note: number 60"));
    assert!(first.text("pager-first").is_none(), "the first page has no link back to itself");

    let next = first.attribute("[data-test=pager-next]", "href").expect("a later page follows");
    let second = console.page(&next).await;
    let actors = second.texts("actor");
    assert_eq!(actors.len(), 10);
    assert_eq!((actors[0].as_str(), actors[9].as_str()), ("person10", "person1"));
    assert!(second.text("pager-next").is_none(), "the last page");
    assert_eq!(second.attribute("[data-test=pager-first]", "href").as_deref(), Some("/audit"));
}

#[tokio::test]
async fn the_audit_shows_the_last_week_and_filters_by_date_action_person_and_task() {
    let database = Database::fresh().await;
    // Within the year for which the server keeps the entries.
    let long_ago = utc_today().saturating_sub(jiff::Span::new().days(100));
    sqlx::query(
        "INSERT INTO downbeat.audit (at, actor, action, task_name) VALUES
             ($1::text::date::timestamp AT TIME ZONE 'UTC' - interval '1 second', 'asha@example.com', 'pause', 'echo'),
             ($1::text::date::timestamp AT TIME ZONE 'UTC', 'asha@example.com', 'retry', 'echo'),
             (now() - interval '8 days', 'ravi@example.com', 'start', 'echo'),
             (now(), 'Ravi@example.com', 'start', 'shout'),
             (now(), 'asha@example.com', 'start', 'echo')",
    )
    .bind(long_ago.to_string())
    .execute(&database.pool)
    .await
    .unwrap();
    let (_app, console) = local_console(&database).await;
    let shown = async |address: &str| {
        let page = console.page(address).await;
        page.texts("actor").into_iter().zip(page.texts("action")).map(|(who, did)| format!("{who} {did}")).collect()
    };
    let recent = ["asha@example.com start", "Ravi@example.com start"];

    let week: Vec<String> = shown("/audit").await;
    assert_eq!(week, recent, "the last seven days");
    let form = console.page("/audit").await;
    assert_eq!(form.attribute("#filter-to", "value"), Some(utc_today().to_string()), "the form names the dates shown");
    let everything: Vec<String> = shown("/audit?from=&to=").await;
    assert_eq!(everything.len(), 5, "emptied dates hold nothing back");
    let one_day: Vec<String> = shown(&format!("/audit?from={long_ago}&to={long_ago}")).await;
    assert_eq!(one_day, ["asha@example.com retry"], "whole days, the last included");
    let person: Vec<String> = shown("/audit?actor=RAVI").await;
    assert_eq!(person, ["Ravi@example.com start"], "part of a name, ignoring case");
    let task: Vec<String> = shown("/audit?from=&task=echo&action=pause").await;
    assert_eq!(task, ["asha@example.com pause"]);

    assert_eq!(console.get("/audit?from=soon").await.text("error").as_deref(), Some("`soon` is not a date"));
    assert_eq!(console.get("/audit?actor=%00").await.status, 400, "no database error");
    assert_eq!(console.get("/audit?action=paused").await.status, 400, "a word outside its set is refused");
}

#[tokio::test]
async fn pausing_everything_previews_then_applies_and_the_queues_refresh_as_a_fragment() {
    let (database, _app, console) = fresh_local_console().await;
    let list = console.page("/queues").await;
    assert!(list.texts("name").contains(&"default".to_owned()));
    assert!(console.page("/pauses/all/all").await.text("pause-form").is_some());

    let fields = [("note", "disk maintenance"), ("until_resumed", "true")];
    let before = written(&database).await;
    let preview = console.preview("/pauses/all/all", &fields).await;
    assert_eq!(preview.status, 200);
    let effects = preview.text("effects").unwrap();
    assert!(effects.starts_with("Would hold every run of every task until resumed"), "{effects}");
    assert_eq!(preview.attribute("[data-test=note]", "value").as_deref(), Some("disk maintenance"));
    let misnamed = console.preview("/pauses/all/everything", &fields).await;
    assert_eq!(misnamed.status, 404, "any other name would hold every run and show nowhere");
    assert_eq!(written(&database).await, before, "a preview writes nothing");

    let after = console.act("/pauses/all/all", &fields).await;
    assert_eq!(after.text("heading").as_deref(), Some("Queues"), "the confirmed pause goes back to the queues");
    let paused = after.text("paused-everything").expect("the page says everything is paused");
    assert!(paused.contains("by local@localhost: disk maintenance"), "{paused}");
    assert_eq!(last_audit(&database).await, (PERSON.to_owned(), "pause all".to_owned()));
    for elsewhere in ["/", "/tasks/echo"] {
        let page = console.page(elsewhere).await;
        let banner = page.text("paused-everything").unwrap_or_else(|| panic!("{elsewhere} says everything is paused"));
        assert!(banner.contains("disk maintenance"), "{elsewhere}: {banner}");
    }

    // Held by the pause, the run stays queued, so the section keeps refreshing itself.
    seed_queued(&database, "echo", 1).await;
    let fragment = console.refresh("/queues").await.text().await.unwrap();
    assert!(!fragment.contains(r#"data-test="sections""#), "a partial refresh gets the page without its frame");
    let fragment = scraper::Html::parse_fragment(&fragment);
    let section = scraper::Selector::parse("section[data-test=queues][data-live-url=\"/queues\"]").unwrap();
    assert!(fragment.select(&section).next().is_some(), "the live section refreshes while work waits");
    let queued = scraper::Selector::parse("[data-test=queued]").unwrap();
    let queued: Vec<String> = fragment.select(&queued).map(|element| element.text().collect()).collect();
    assert!(queued.contains(&"1".to_owned()), "{queued:?}");

    let after = console.act("/pauses/all/all/resume", &[]).await;
    assert!(after.text("paused-everything").is_none());
    assert_eq!(last_audit(&database).await, (PERSON.to_owned(), "resume all".to_owned()));
}

#[tokio::test]
async fn a_queue_pauses_until_a_time_in_the_definitions_zone_and_resumes() {
    let (database, _app, console) = fresh_local_console().await;

    let form = console.page("/pauses/queue/default").await;
    let unpaused_queues = console.page("/queues").await;
    assert_eq!(
        unpaused_queues.html.select(&scraper::Selector::parse("h2 form").unwrap()).count(),
        0,
        "queues page never nests a form inside an h2"
    );
    assert!(
        unpaused_queues.html.select(&scraper::Selector::parse(".section-head > h2").unwrap()).next().is_some(),
        "queue headings use .section-head"
    );
    assert_eq!(form.attribute("form[data-test=pause-form]", "action").as_deref(), Some("/pauses/queue/default"));
    let fields = [("note", "nightly copy"), ("until", "2099-01-02T03:04")];
    let before = written(&database).await;
    let preview = console.preview("/pauses/queue/default", &fields).await;
    assert!(preview.text("effects").unwrap().starts_with("Would hold every run on queue default until"));
    assert_eq!(written(&database).await, before, "a preview writes nothing");

    let after = console.act("/pauses/queue/default", &fields).await;
    assert_eq!(
        after.html.select(&scraper::Selector::parse("h2 form").unwrap()).count(),
        0,
        "paused queue resume form is not nested inside h2"
    );
    assert!(
        after.html.select(&scraper::Selector::parse(".section-head > .actions > form").unwrap()).next().is_some(),
        "paused queue resume form sits in .section-head > .actions"
    );
    let paused = after.text("paused").expect("the queue shows its pause");
    assert!(paused.contains("until 2099-01-02 03:04:00 by local@localhost: nightly copy"), "{paused}");
    let until: String = sqlx::query_scalar("SELECT until::text FROM downbeat.pause WHERE kind = 'queue'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(until.starts_with("2099-01-02 03:04:00"), "the test product's zone is UTC: {until}");
    assert_eq!(last_audit(&database).await, (PERSON.to_owned(), "pause queue".to_owned()));

    let resume = console.preview("/pauses/queue/default/resume", &[]).await;
    assert!(resume.text("effects").unwrap().starts_with("Would resume queue default"));
    console.act("/pauses/queue/default/resume", &[]).await;
    assert_eq!(count(&database, "SELECT count(*) FROM downbeat.pause").await, 0);
    assert_eq!(last_audit(&database).await, (PERSON.to_owned(), "resume queue".to_owned()));
    let details = console.page("/audit").await.texts("detail");
    assert!(details[1].contains("until: 2099-01-02 03:04:00"), "in the page's zone, as its other times: {details:?}");
}

#[tokio::test]
async fn a_refused_action_shows_why_and_writes_nothing() {
    let (database, _app, console) = fresh_local_console().await;
    let before = written(&database).await;

    let no_note = console.preview("/pauses/all/all", &[("note", " "), ("until_resumed", "true")]).await;
    assert_eq!(no_note.status, 400);
    assert!(no_note.text("refused").unwrap().starts_with("A pause needs a note saying why"));
    let not_paused = console.preview("/pauses/queue/default/resume", &[("confirm", "yes")]).await;
    assert_eq!(not_paused.status, 409);
    assert!(not_paused.text("refused").unwrap().starts_with("Queue default is not paused"));
    let bad_time = console.preview("/pauses/queue/default", &[("note", "copy"), ("until", "soon")]).await;
    assert_eq!(bad_time.status, 422);
    assert!(bad_time.text("refused").unwrap().starts_with("Soon is not a date and time"));
    let unknown = console.preview("/pauses/queue/nobody", &[("note", "x"), ("until_resumed", "true")]).await;
    assert_eq!(unknown.status, 404);
    assert_eq!(written(&database).await, before, "a refusal writes nothing");
}

#[tokio::test]
async fn a_long_queue_says_its_reasons_are_of_the_longest_waiting() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 501).await;
    sqlx::query("UPDATE downbeat.run SET queue = 'quick'").execute(&database.pool).await.unwrap();
    let (_app, console) = local_console(&database).await;

    let queues = console.page("/queues").await;
    assert_eq!(queues.texts("queued").iter().filter(|count| *count == "501").count(), 1);
    assert_eq!(queues.texts("reasons-of"), ["Of the 500 that have waited longest:"], "{}", queues.html.html());
}

#[tokio::test]
async fn the_report_says_each_day_in_words_without_a_pointer() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;
    console.act("/tasks/echo/start", &[("input.text", "x")]).await;
    support::eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE status = 'succeeded')",
        support::SOON,
    )
    .await;

    let report = console.page("/report").await;
    let words = report.texts("report-days");
    assert_eq!(words.len(), 1, "one fold");
    assert!(words[0].contains(&format!("{}: 1 run (1 succeeded)", utc_today())), "{words:?}");
}
