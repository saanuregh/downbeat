//! The console's backfills: the preview asks about each task that would leave dates not done, and
//! starts only as it was previewed.

use crate::support::console::local_console_in;
use crate::support::{Database, SOON, eventually, fresh_local_console};
use downbeat_e2e::ScheduleGroup;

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
    assert!(ended.text("state").unwrap().starts_with("failed 2 of 2 dates are not done."), "{:?}", ended.text("state"));
    assert_eq!(ended.text("counts"), None, "the sentence has them");
    assert_eq!(ended.attribute("#filter-dates [selected]", "value").as_deref(), Some("not_done"), "by itself");
    assert_eq!(ended.texts("date-row").len(), 2);
    assert_eq!(ended.text("Left out").as_deref(), Some("second_chained_waiter"));
    let retry = ended.attribute("form:has(> [data-test=retry])", "action").expect("a date not done is retried");
    assert!(retry.starts_with("/runs/") && retry.ends_with("/retry"), "{retry}");
    let all = console.page("/backfills/1?dates=all").await;
    assert_eq!(all.texts("date-row").len(), 2);
    assert_eq!(all.attribute("#filter-dates [selected]", "value").as_deref(), Some("all"));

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
async fn a_backfill_run_again_keeps_every_choice_of_the_first() {
    let (database, _app, console) = fresh_local_console().await;
    // As the API may start one: a task that runs first though nothing waits for it, and one that goes
    // without conditions it does not have. One that ran first is gone since.
    let first: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, state, reason, created_by,
                                        run_first, ignore_conditions_of, leave_out)
         VALUES ('starts_two_waiters', '2026-01-05', '2026-01-06', '2026-01-07', 'failed', 'Stopped.', 'test',
                 '{gone_since,tells_today,awaited_by_a_waiter}', '{starts_two_waiters}', '{second_chained_waiter}')
         RETURNING backfill_id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let form = console.page(&format!("{BACKFILL}?again={first}")).await;
    assert_eq!(form.text("cannot-run-first").as_deref(), Some("No longer able to run first: gone_since."));
    let filled = form.fields("[data-test=backfill-form] input:not([type=radio]:not([checked]))");
    let filled: Vec<(&str, &str)> = filled.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    console.act(BACKFILL, &filled).await;
    let choices = "SELECT run_first, ignore_conditions_of, leave_out, only_missing FROM downbeat.backfill
                    ORDER BY backfill_id DESC LIMIT 1";
    let again: (Vec<String>, Vec<String>, Vec<String>, bool) =
        sqlx::query_as(choices).fetch_one(&database.pool).await.unwrap();
    let named = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    let expected = (
        named(&["tells_today", "awaited_by_a_waiter"]),
        named(&["starts_two_waiters"]),
        named(&["second_chained_waiter"]),
        true,
    );
    assert_eq!(again, expected);

    eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'running')", SOON)
        .await;
    let nothing = console.preview(BACKFILL, &filled).await;
    assert!(nothing.text("nothing-to-run").is_some(), "{}", nothing.html.html());
    let back = console.back(&nothing).await;
    let kept = back.fields("[name^='choice.'], [name^='lacks.'], [name=also_first]");
    assert_eq!(kept.len(), 5, "to choose every date with the same answers: {kept:?}");
}

#[tokio::test]
async fn an_ended_backfills_page_says_what_is_left_of_it() {
    let (database, _app, console) = fresh_local_console().await;
    let pool = &database.pool;
    let ended = "SELECT NOT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'running')";
    // Every date of the week is done by the first backfill, and the second has only Monday's.
    for to in ["2026-01-09", "2026-01-05"] {
        console.act("/tasks/dated/backfill", &[("from", "2026-01-05"), ("to", to)]).await;
        eventually(pool, ended, SOON).await;
    }
    let as_if = async |set: &str| {
        let update = format!(
            "UPDATE downbeat.backfill SET state = 'failed', reason = 'Stopped at 2026-01-05: it broke.', {set}
              WHERE backfill_id = 2"
        );
        sqlx::query(sqlx::AssertSqlSafe(update)).execute(pool).await.unwrap();
        let page = console.page("/backfills/2").await;
        (page.text("reason").unwrap(), page.text("counts").unwrap(), page.text("run-again"))
    };
    let stopped = "Stopped at 2026-01-05: it broke.";
    let rest = Some("Run the rest…".to_owned());
    assert_eq!(
        as_if("to_date = '2026-01-09'").await,
        (stopped.to_owned(), "1 done, 4 not started".to_owned(), rest.clone())
    );
    assert_eq!(
        as_if("only_missing = true").await,
        (
            format!("Every date still on record is done now. When the backfill ended: {stopped}"),
            "1 done".to_owned(),
            None
        ),
        "the other dates have nothing missing"
    );
    // A rule that fails, or a schedule that is gone, leaves unknown what is to come.
    assert_eq!(as_if("schedule = 'gone'").await, (stopped.to_owned(), "1 done".to_owned(), rest));

    // One date it left is retried and done, which the sentence of its end does not know.
    let counted = "2 of 2 dates are not done. The first is 2026-01-05: it broke.";
    sqlx::query("UPDATE downbeat.backfill SET schedule = NULL, reason = $1 WHERE backfill_id = 2")
        .bind(counted)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(console.page("/backfills/2").await.text("counts").as_deref(), Some("1 done"));
}

#[tokio::test]
async fn an_emptied_input_is_asked_for_again_and_not_taken_from_a_schedule() {
    let database = Database::fresh().await;
    let (_app, console) = local_console_in(&database, ScheduleGroup::Rules).await;
    let path = "/tasks/takes_a_day/backfill";
    assert_eq!(console.page(path).await.texts("filled-from").len(), 1, "a schedule fills it in at first");
    let emptied = console.preview(path, &[&RANGE[..], &[("input_json", "")]].concat()).await;
    assert!(emptied.text("refused").is_some_and(|why| why.contains("takes an input")), "{}", emptied.html.html());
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

    let itself = [&RANGE[..], &[("start_with", "first_chained_waiter")]].concat();
    assert_eq!(console.preview(backfill, &itself).await.texts("verdict"), ["2 blocked"], "without its parent");

    let asked = [&RANGE[..], &[("start_with", "starts_two_waiters")]].concat();
    let preview = console.preview(backfill, &asked).await;
    assert_eq!(preview.text("heading").as_deref(), Some("Backfill first_chained_waiter?"));
    assert!(preview.text("facts").unwrap().contains("starts with starts_two_waiters"));
    console.act(backfill, &[&asked[..], &ANSWERS].concat()).await;
    let started: String =
        sqlx::query_scalar("SELECT task_name FROM downbeat.backfill").fetch_one(&database.pool).await.unwrap();
    assert_eq!(started, "starts_two_waiters");
}
