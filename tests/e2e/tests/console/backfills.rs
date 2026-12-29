//! The console's backfills: the preview asks about each task that would leave dates not done, and
//! starts only as it was previewed.

use crate::support::{SOON, eventually, fresh_local_console};

const BACKFILL: &str = "/tasks/starts_two_waiters/backfill";
const RANGE: [(&str, &str); 2] = [("from", "2026-01-05"), ("to", "2026-01-06")];
/// The answers to the two questions `starts_two_waiters` raises: each follower waits for
/// `awaited_by_a_waiter`.
const ANSWERS: [(&str, &str); 4] = [
    ("lacks.first_chained_waiter", "awaited_by_a_waiter"),
    ("choice.first_chained_waiter", "run_first"),
    ("lacks.second_chained_waiter", "awaited_by_a_waiter"),
    ("choice.second_chained_waiter", "leave_out"),
];

#[tokio::test]
async fn a_backfill_with_a_blocked_task_starts_once_the_person_says_what_it_does() {
    let (database, _app, console) = fresh_local_console().await;
    let asked = console.preview(BACKFILL, &RANGE).await;
    assert_eq!(asked.texts("question").len(), 2, "one for each blocked task");
    assert_eq!(asked.texts("verdict"), ["2 run", "2 blocked", "2 blocked"]);
    assert!(asked.text("confirm").is_none(), "nothing to start while a question is open");
    assert!(asked.text("preview-again").is_some());

    let answered = [&RANGE[..], &ANSWERS].concat();
    let preview = console.preview(BACKFILL, &answered).await;
    assert_eq!(preview.texts("verdict"), ["2 run", "2 run", "2 run", "2 left out"], "the awaited task is first");
    assert_eq!(preview.attribute("[value=run_first][checked]", "name").as_deref(), Some("choice.first_chained_waiter"));
    // Back and Preview keep the answers.
    let form = console.back(&preview).await;
    assert_eq!(form.attribute("[name='choice.second_chained_waiter']", "value").as_deref(), Some("leave_out"));

    // An answer changed on the page is previewed before anything starts.
    let changed = [&answered[..], &[("confirm", "yes"), ("previewed", "first_chained_waiter=run_first")]].concat();
    let again = console.preview(BACKFILL, &changed).await;
    assert!(again.text("changed").is_some(), "{}", again.html.html());
    let started: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    assert_eq!(started, 0);

    console.act(BACKFILL, &answered).await;
    let (first, left_out): (Vec<String>, Vec<String>) =
        sqlx::query_as("SELECT run_first, leave_out FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    assert_eq!((first, left_out), (vec!["awaited_by_a_waiter".to_owned()], vec!["second_chained_waiter".to_owned()]));
}

#[tokio::test]
async fn dates_may_stay_not_done_only_in_a_backfill_that_goes_on() {
    let (_database, _app, console) = fresh_local_console().await;
    let as_is = ANSWERS.map(|(name, value)| (name, if name.starts_with("choice.") { "as_is" } else { value }));
    let stops = console.preview(BACKFILL, &[&RANGE[..], &as_is].concat()).await;
    assert!(stops.text("confirm").is_none() && stops.attribute("[value=as_is]", "name").is_none());
    let goes_on = [&RANGE[..], &as_is, &[("continue_on_failure", "true")]].concat();
    let goes_on = console.preview(BACKFILL, &goes_on).await;
    assert_eq!(goes_on.text("stops").as_deref(), Some("It would go on, and end failed: all 2 dates are not done."));
    assert!(goes_on.text("confirm").is_some());
}

#[tokio::test]
async fn a_backfills_page_leads_from_a_date_that_is_not_done_to_mending_it() {
    let (database, _app, console) = fresh_local_console().await;
    let answers = [
        ("lacks.first_chained_waiter", "awaited_by_a_waiter"),
        ("choice.first_chained_waiter", "as_is"),
        ("choice.second_chained_waiter", "leave_out"),
        ("continue_on_failure", "true"),
    ];
    let request = [&RANGE[..], &answers].concat();
    console.act(BACKFILL, &request).await;
    eventually(&database.pool, "SELECT state = 'failed' FROM downbeat.backfill", SOON).await;

    let ended = console.page("/backfills/1").await;
    assert_eq!(ended.text("state").as_deref(), Some("failed"));
    assert_eq!(ended.text("counts").as_deref(), Some("0 done · 2 not done"));
    assert_eq!(ended.texts("date-row").len(), 2);
    assert_eq!(ended.text("Left out").as_deref(), Some("second_chained_waiter"));
    let retry = ended.attribute("form:has(> [data-test=retry])", "action").expect("a date not done is retried");
    assert!(retry.starts_with("/runs/") && retry.ends_with("/retry"), "{retry}");
    let all = console.page("/backfills/1?dates=all").await;
    assert_eq!(all.texts("date-row").len(), 2);

    assert_eq!(ended.text("run-again").as_deref(), Some("Run the 2 again…"));
    let form = console.page(&ended.attribute("[data-test=run-again]", "href").unwrap()).await;
    assert_eq!(form.attribute("#from", "value").as_deref(), Some("2026-01-05"));
    assert!(form.attribute("[data-test=missing][checked]", "name").is_some(), "only the dates it left");
    assert!(form.attribute("#continue-on-failure[checked]", "name").is_some());
    assert_eq!(form.attribute("[name='choice.second_chained_waiter']", "value").as_deref(), Some("leave_out"));
    assert_eq!(console.get("/backfills/2").await.status, 404);
    assert_eq!(console.get("/tasks/dated/backfill?again=1").await.status, 404, "another task's backfill");
}

#[tokio::test]
async fn a_linked_tasks_backfill_starts_with_the_task_that_leads_to_it() {
    let (database, _app, console) = fresh_local_console().await;
    let backfill = "/tasks/first_chained_waiter/backfill";
    let form = console.page(backfill).await;
    let start_with = |value: &str| format!("[name=start_with][value={value}]");
    assert!(form.attribute(&format!("{}[checked]", start_with("starts_two_waiters")), "value").is_some());
    assert!(form.attribute(&start_with("first_chained_waiter"), "value").is_some(), "or with itself");
    let first = console.page(BACKFILL).await;
    assert!(first.attribute("[name=start_with]", "value").is_none(), "nothing leads to it, so nothing to choose");

    let asked = [&RANGE[..], &[("start_with", "starts_two_waiters")]].concat();
    let preview = console.preview(backfill, &asked).await;
    assert_eq!(preview.text("heading").as_deref(), Some("Backfill first_chained_waiter?"));
    assert!(preview.text("subtitle").unwrap().contains("starts with starts_two_waiters"));
    console.act(backfill, &[&asked[..], &ANSWERS].concat()).await;
    let started: String =
        sqlx::query_scalar("SELECT task_name FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    assert_eq!(started, "starts_two_waiters");

    let itself = [&RANGE[..], &[("start_with", "first_chained_waiter")]].concat();
    assert_eq!(console.preview(backfill, &itself).await.texts("verdict"), ["2 blocked"], "without its parent");
}
