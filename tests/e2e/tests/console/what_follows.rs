//! What a run's page and its chain's page say of the tasks after it, and the way from a run that waits to
//! starting what it waits for.

use uuid::Uuid;

use crate::support::console::Page;
use crate::support::{SOON, eventually, finished, fresh_local_console};

const FOR_DATE: (&str, &str) = ("for_date", "2026-01-05");
const BOTH_WAIT: &str = "SELECT count(*) = 2 FROM downbeat.run WHERE queued_because = 'waiting_for_task'";

fn hrefs(page: &Page, test: &str) -> Vec<String> {
    let links = scraper::Selector::parse(&format!("[data-test={test}]")).unwrap();
    let links = page.html.select(&links);
    links.map(|link| link.value().attr("href").expect("a link").to_owned()).collect()
}

#[tokio::test]
async fn a_run_leads_to_starting_what_the_tasks_after_it_wait_for_and_they_go_on_by_themselves() {
    let (database, _app, console) = fresh_local_console().await;
    let pool = &database.pool;
    console.act("/tasks/starts_two_waiters/start", &[FOR_DATE]).await;
    eventually(pool, BOTH_WAIT, SOON).await;
    let (root, chain): (Uuid, Uuid) =
        sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run WHERE task_name = 'starts_two_waiters'")
            .fetch_one(pool)
            .await
            .unwrap();
    let start = "/tasks/awaited_by_a_waiter/start?for_date=2026-01-05";
    let page = console.page(&format!("/runs/{root}")).await;
    assert_eq!(page.text("follows-counts").as_deref(), Some("· 2 queued"));
    let rows = page.texts("follows-row");
    assert!(rows[0].contains("first_chained_waiter") && rows[0].contains("and expires at"), "{rows:?}");
    assert_eq!(hrefs(&page, "start-awaited"), [start, start]);
    assert_eq!(hrefs(&console.page(&format!("/chains/{chain}")).await, "start-awaited"), [start, start]);

    // The waiting run's own page has the way out among its buttons, and names what it follows.
    let waiting = console.page(&hrefs(&page, "follows-run")[0]).await;
    assert_eq!(hrefs(&waiting, "start-awaited"), [start]);
    assert_eq!(waiting.text("parents").as_deref(), Some("starts_two_waiters"));
    assert!(waiting.text("nothing-running").is_some() && waiting.text("follows-counts").is_none());
    let form = console.page(start).await;
    assert_eq!(form.attribute("#for-date", "value").as_deref(), Some("2026-01-05"));
    assert!(form.attribute("[data-test=another-date]", "checked").is_some());

    database.hold("awaited_by_a_waiter").await;
    console.act(start, &[FOR_DATE]).await;
    let awaited: Uuid = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE task_name = 'awaited_by_a_waiter'")
        .fetch_one(pool)
        .await
        .unwrap();
    // A dry run of it would end no wait, so it does not stand in the way of starting it.
    let dry_run = "UPDATE downbeat.run SET dry_run = $1 WHERE run_id = $2";
    sqlx::query(dry_run).bind(true).bind(awaited).execute(pool).await.unwrap();
    assert_eq!(hrefs(&console.page(&format!("/runs/{root}")).await, "start-awaited"), [start, start]);
    sqlx::query(dry_run).bind(false).bind(awaited).execute(pool).await.unwrap();
    let page = console.page(&format!("/runs/{root}")).await;
    assert_eq!(page.texts("under-way").len(), 2, "{}", page.html.html());
    assert!(page.html.html().contains(&format!("href=\"/runs/{awaited}\"")) && page.text("start-awaited").is_none());

    database.release().await;
    assert_eq!(finished(pool, awaited, SOON).await.status, "succeeded");
    eventually(pool, "SELECT count(*) = 4 FROM downbeat.run WHERE status = 'succeeded'", SOON).await;
    let page = console.page(&format!("/runs/{root}")).await;
    assert_eq!(page.text("follows-counts").as_deref(), Some("· 2 succeeded"));
    assert!(page.text("under-way").is_none() && page.text("start-awaited").is_none());
}

#[tokio::test]
async fn tasks_that_will_not_run_say_so_however_far_down_they_are() {
    let (database, _app, console) = fresh_local_console().await;
    let run = console.act("/tasks/rehearsal_parent/start", &[("without_children", "true"), ("input.text", "a")]).await;
    assert_eq!(run.status, 200, "{}", run.html.html());
    let id: Uuid = sqlx::query_scalar("SELECT run_id FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(finished(&database.pool, id, SOON).await.status, "succeeded");
    let page = console.page(&format!("/runs/{id}")).await;
    assert_eq!(page.text("follows-counts").as_deref(), Some("· 3 not run"));
    let rows = page.texts("follows-row").join("\n");
    let alone = "Did not run: rehearsal_parent was started without the tasks that follow it.";
    assert_eq!(rows.matches(alone).count(), 2, "{rows}");
    assert!(rows.contains("Did not run: not_rehearsed_child did not run in this chain."), "{rows}");
}

#[tokio::test]
async fn a_task_after_the_run_is_listed_when_nothing_can_run_it_or_no_link_leads_to_it_any_more() {
    let (database, _app, console) = fresh_local_console().await;
    let run_of = async |task: &str| -> Uuid {
        let run = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE task_name = $1").bind(task);
        run.fetch_one(&database.pool).await.unwrap()
    };
    console.act("/tasks/before_switched_off/start", &[]).await;
    let page = console.page(&format!("/runs/{}", run_of("before_switched_off").await)).await;
    let row = page.text("follows-row").expect("the task that is off");
    assert!(row.contains("Left out: switched_off is off in this deployment"), "{row}");

    // It also follows a task that this chain does not reach.
    console.act("/tasks/sings_loud/start", &[]).await;
    let run = run_of("sings_loud").await;
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
    let row = console.page(&format!("/runs/{run}")).await.text("follows-row").unwrap();
    assert!(row.contains("Did not run: sings_soft did not run in this chain."), "{row}");

    // As after a deploy that dropped the task: its run stays in the chain.
    console.act("/tasks/may_fail/start", &[("input.text", "a")]).await;
    let run = run_of("may_fail").await;
    eventually(&database.pool, "SELECT count(*) = 1 FROM downbeat.run WHERE task_name = 'after_may_fail'", SOON).await;
    let child = run_of("after_may_fail").await;
    assert_eq!(finished(&database.pool, child, SOON).await.status, "succeeded");
    let renamed = "UPDATE downbeat.run SET task_name = 'dropped_since' WHERE run_id = $1";
    sqlx::query(renamed).bind(child).execute(&database.pool).await.unwrap();
    let page = console.page(&format!("/runs/{run}")).await;
    let rows = page.texts("follows-row");
    assert!(rows.iter().any(|row| row.starts_with("dropped_sincesucceeded")), "{rows:?}");
}

/// A pause of a task that follows shows before the start, and afterwards wherever its run is listed.
#[tokio::test]
async fn a_paused_task_is_said_to_be_held_before_and_after_a_start_and_a_backfill() {
    let (database, _app, console) = fresh_local_console().await;
    let pool = &database.pool;
    console.act("/tasks/awaited_by_a_waiter/start", &[FOR_DATE]).await;
    eventually(pool, "SELECT count(*) = 1 FROM downbeat.run WHERE status = 'succeeded'", SOON).await;
    database.hold("first_chained_waiter").await;

    let start = "/tasks/starts_two_waiters/start";
    let preview = console.preview(start, &[FOR_DATE]).await;
    assert_eq!(preview.texts("verdict"), ["runs", "held", "runs"], "{}", preview.html.html());
    let held = "It is paused by test until resumed (held); its run expires if held for 1d";
    assert!(preview.texts("plan-row")[1].ends_with(held), "{:?}", preview.texts("plan-row"));
    assert!(preview.text("confirm").is_some(), "a pause does not stop a start");

    console.act(start, &[FOR_DATE]).await;
    eventually(pool, "SELECT count(*) = 3 FROM downbeat.run WHERE status = 'succeeded'", SOON).await;
    let (root, chain): (Uuid, Uuid) =
        sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run WHERE task_name = 'starts_two_waiters'")
            .fetch_one(pool)
            .await
            .unwrap();
    let reason = "Held: paused by test until resumed (held).";
    let follows = console.page(&format!("/runs/{root}")).await.texts("follows-row");
    assert!(follows[0].ends_with(reason), "as the run's own page says: {follows:?}");
    let steps = console.page(&format!("/chains/{chain}")).await.texts("step");
    assert!(steps.iter().any(|step| step.contains(reason)), "{steps:?}");

    let backfill = "/tasks/starts_two_waiters/backfill";
    let range = [("from", "2026-01-05"), ("to", "2026-01-05")];
    let preview = console.preview(backfill, &range).await;
    assert_eq!(preview.texts("verdict"), ["1 run", "1 held", "1 run"], "{}", preview.html.html());
    console.act(backfill, &range).await;
    let waits = "SELECT count(*) = 1 FROM downbeat.run r JOIN downbeat.chain c USING (chain_id)
                  WHERE c.backfill_id = 1 AND r.task_name = 'first_chained_waiter' AND r.status = 'queued'";
    eventually(pool, waits, SOON).await;
    eventually(pool, "SELECT count(*) = 5 FROM downbeat.run WHERE status = 'succeeded'", SOON).await;
    let on = "On 2026-01-05, date 1 of 1: first_chained_waiter is queued. Held: paused by test until resumed (held).";
    assert_eq!(console.page("/backfills/1").await.text("reason").as_deref(), Some(on));

    database.release().await;
    eventually(pool, "SELECT state = 'done' FROM downbeat.backfill", SOON).await;
}
