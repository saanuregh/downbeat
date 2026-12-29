//! What a start's preview shows of the whole chain, and the way from it to settling what holds a task up.

use crate::support::{SOON, finished, fresh_local_console};

const START: &str = "/tasks/starts_two_waiters/start";
const FOR_DATE: (&str, &str) = ("for_date", "2026-01-05");

#[tokio::test]
async fn a_task_held_up_is_named_with_a_way_to_settle_it_first() {
    let (_database, _app, console) = fresh_local_console().await;
    let preview = console.preview(START, &[FOR_DATE]).await;
    assert_eq!(preview.texts("verdict"), ["runs", "waits", "waits"], "{}", preview.html.html());
    let held_up = preview.text("held-up").expect("what holds the followers up");
    assert!(held_up.contains("first_chained_waiter would wait for awaited_by_a_waiter"), "{held_up}");
    assert!(held_up.contains("expires after 1d, with an alert"), "{held_up}");
    assert!(preview.text("confirm").is_some(), "waiting is a fair choice");

    // The button posts the form to the backfill's page, which asks its questions about the one date.
    let backfill = preview.attribute("[data-test=backfill-instead]", "formaction").expect("a backfill of the date");
    let posted = preview.fields("[data-test=confirm-form] input[type=hidden]:not([name=csrf])");
    let posted: Vec<(&str, &str)> = posted.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    let asked = console.preview(&backfill, &posted).await;
    assert_eq!(asked.text("subtitle").unwrap().split(" · ").next(), Some("2026-01-05 to 2026-01-05"));
    assert_eq!(asked.texts("question").len(), 2, "{}", asked.html.html());

    // Nothing to backfill in place of a dry run, or of a start with nothing after it.
    let alone = console.preview(START, &[FOR_DATE, ("without_children", "true")]).await;
    assert_eq!(alone.texts("verdict"), ["runs"]);
    assert!(alone.text("held-up").is_none() && alone.text("backfill-instead").is_none());
}

#[tokio::test]
async fn a_chain_with_nothing_missing_is_only_a_table() {
    let (database, _app, console) = fresh_local_console().await;
    let awaited = console.act("/tasks/awaited_by_a_waiter/start", &[FOR_DATE]).await;
    assert_eq!(awaited.status, 200);
    let run = sqlx::query_scalar("SELECT run_id FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
    let preview = console.preview(START, &[FOR_DATE]).await;
    assert_eq!(preview.texts("verdict"), ["runs", "runs", "runs"]);
    for absent in ["held-up", "notes", "backfill-instead", "false-conditions"] {
        assert!(preview.text(absent).is_none(), "{absent}: {}", preview.html.html());
    }
}

#[tokio::test]
async fn a_start_that_ignores_its_conditions_says_which_are_false_and_one_that_joins_a_run_links_to_it() {
    let (database, _app, console) = fresh_local_console().await;
    let waits = "/tasks/waits_for_awaited/start";
    let held_up = console.preview(waits, &[FOR_DATE]).await;
    assert_eq!(held_up.texts("verdict"), ["waits"], "the started task may be the one held up");
    assert!(held_up.text("held-up").is_some() && held_up.text("backfill-instead").is_some());
    let forced = console.preview(waits, &[FOR_DATE, ("ignore_conditions", "true")]).await;
    assert_eq!(forced.texts("verdict"), ["runs"]);
    assert_eq!(forced.text("false-conditions").as_deref(), Some("waits for awaited_by_a_waiter"));

    let run_of = async |task: &str| -> uuid::Uuid {
        let run = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE task_name = $1").bind(task);
        run.fetch_one(&database.pool).await.unwrap()
    };
    console.act(waits, &[FOR_DATE]).await;
    let waiting = console.preview(waits, &[FOR_DATE]).await;
    let row = waiting.text("plan-row").unwrap();
    assert!(row.contains("For awaited_by_a_waiter, ") && row.contains("already queued for the same work"), "{row}");
    let link = waiting.attribute("[data-test=plan-row] a.mono", "href");
    assert_eq!(link, Some(format!("/runs/{}", run_of("waits_for_awaited").await)));

    database.hold("awaited_by_a_waiter").await;
    console.act("/tasks/awaited_by_a_waiter/start", &[FOR_DATE]).await;
    let run = run_of("awaited_by_a_waiter").await;
    let joins = console.preview("/tasks/awaited_by_a_waiter/start", &[FOR_DATE]).await;
    assert!(joins.text("plan-row").unwrap().contains("already queued for the same work"), "{}", joins.html.html());
    assert_eq!(joins.attribute("[data-test=plan-row] a.mono", "href"), Some(format!("/runs/{run}")));
}
