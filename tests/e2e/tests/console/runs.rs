//! The runs, run and chain screens in `DOWNBEAT_LOCAL` mode, read and used as a person does: the list
//! filters and pages in the database, a live section answers a partial refresh with itself alone, and every
//! action on a run or chain previews without writing, applies on confirm as `local@localhost`,
//! and shows a refusal when the run's state does not allow it.

use crate::support;

use downbeat_e2e::Text;
use serde_json::json;
use support::console::Page;
use support::rpc::{fresh_local_rpc, local_rpc_without_worker};
use support::{Console, Database, SOON, chain_of, eventually, finished, seed_queued, snapshot};
use uuid::Uuid;

const PERSON: &str = "local@localhost";

/// The ids of the runs of `task`, oldest first.
async fn runs_of(database: &Database, task: &str) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE task_name = $1 ORDER BY created_at, run_id")
        .bind(task)
        .fetch_all(&database.pool)
        .await
        .unwrap()
}

/// Who the audit says did `action`, every time.
async fn audited(database: &Database, action: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT actor FROM downbeat.audit WHERE action = $1 ORDER BY audit_id")
        .bind(action)
        .fetch_all(&database.pool)
        .await
        .unwrap()
}

/// Waits until the worker has finished every run, so a later preview's snapshot holds still.
async fn all_finished(database: &Database) {
    eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL)", SOON).await;
}

/// Previews `path` with `fields`, checks the preview says what it would do and wrote nothing, then
/// confirms it and returns the page it ends on.
async fn preview_then_confirm(database: &Database, console: &Console, path: &str, fields: &[(&str, &str)]) -> Page {
    let before = snapshot(database).await;
    let preview = console.preview(path, fields).await;
    assert_eq!(preview.status, 200, "{path}:\n{}", preview.html.html());
    assert!(!preview.texts("effects").concat().is_empty(), "{path} says what it would do");
    assert_eq!(snapshot(database).await, before, "the preview of {path} wrote nothing");
    console.act(path, fields).await
}

#[tokio::test]
async fn the_runs_list_filters_and_pages_in_the_database() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 52).await;
    seed_queued(&database, "shout", 1).await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);

    let first = console.page("/runs?task=echo").await;
    assert_eq!(first.texts("run-row").len(), 50, "one page of runs");
    assert!(first.texts("run-task").iter().all(|task| task == "echo"), "only echo's runs");
    assert!(first.attribute("[data-test=\"runs\"]", "data-live-url").is_some(), "the list can refresh");
    let chosen = first.attribute("#filter-task [selected]", "value");
    assert_eq!(chosen.as_deref(), Some("echo"), "the bar shows the filter");
    let next = first.attribute("[data-test=\"pager-next\"]", "href").expect("a next page");
    assert!(next.starts_with("/runs?task=echo&cursor="), "{next}");

    let second = console.page(&next).await;
    assert_eq!(second.texts("run-row").len(), 2, "the rest");
    assert!(second.text("pager-next").is_none(), "no page after the last");
    assert_eq!(second.attribute("[data-test=\"pager-first\"]", "href").as_deref(), Some("/runs?task=echo"));

    let shouts = console.page("/runs?task=shout&status=queued&queue=default").await;
    assert_eq!(shouts.texts("run-task"), ["shout"]);
    let all = console.page("/runs").await;
    assert_eq!(all.texts("run-row").len(), 50);

    let failed = console.page("/runs?status=failed").await;
    assert_eq!(failed.text("runs-table").as_deref(), Some("No runs match."));

    let misspelt = console.get("/runs?status=faild").await;
    assert_eq!(misspelt.status, 400);
    let error = misspelt.text("error").unwrap();
    assert!(error.starts_with("`faild` is not a run status;"), "said in words, not as a type: {error:?}");
}

#[tokio::test]
async fn a_live_section_answers_a_partial_refresh_with_the_page_alone() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 1).await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let run = runs_of(&database, "echo").await[0];
    let chain = chain_of(&database, run).await;

    for (path, section) in
        [("/runs".to_owned(), "runs"), (format!("/runs/{run}"), "run"), (format!("/chains/{chain}"), "chain")]
    {
        let page = console.page(&path).await;
        assert_eq!(page.attribute(&format!("#{section}"), "data-live-url").as_deref(), Some(path.as_str()), "{path}");

        let fragment = console.refresh(&path).await;
        assert_eq!(fragment.status(), 200, "{path}");
        let body = fragment.text().await.unwrap();
        assert!(
            !body.contains("<html") && !body.contains("data-test=\"sections\""),
            "{path} without the frame:\n{body}"
        );
        assert!(body.contains(&format!("id=\"{section}\"")), "{path} holds its live section:\n{body}");
    }
}

#[tokio::test]
async fn a_failed_run_and_its_chain_show_what_happened_and_what_can_be_done() {
    let (database, rpc) = fresh_local_rpc().await;
    let console = Console::new(&rpc.base);
    let started = rpc.start_task("may_fail", Text { text: "fail now".into() }).await.run_id();
    let ended = finished(&database.pool, started, SOON).await;

    let page = console.page(&format!("/runs/{started}")).await;
    let short = &started.simple().to_string()[24..];
    assert_eq!(page.text("heading"), Some(format!("Run {short}")));
    assert!(page.text("facts").unwrap().starts_with("of may_fail for "), "{:?}", page.text("facts"));
    assert_eq!(page.text("reason").unwrap(), ended.reason.replace("Failed: f", "F"), "its status is beside it");
    assert!(page.text("state").unwrap().starts_with("failed"), "{:?}", page.text("state"));
    let found = console.get(&format!("/runs/{short}")).await;
    assert_eq!(found.status, 303, "the short id people see leads to the run");
    assert_eq!(found.headers["location"], format!("/runs/{started}").as_str());
    let typed = console.get(&format!("/runs/{}", short.to_uppercase())).await;
    assert_eq!(typed.headers["location"], format!("/runs/{started}").as_str(), "in capitals too");
    assert_eq!(console.get("/runs/ffffffff").await.status, 404, "a short id of no run is not found");
    for action in ["retry", "restart", "mark-succeeded"] {
        assert!(page.text(action).is_some(), "a failed run offers {action}");
    }
    for action in ["cancel", "check-now"] {
        assert!(page.text(action).is_none(), "a failed run does not offer {action}");
    }
    let mark = page.attribute("header [data-test=status]", "class").unwrap();
    assert!(mark.split(' ').any(|class| class == "bad"), "the header marks the failure: {mark}");
    assert!(page.text("Checkpoint").is_none(), "a run without a checkpoint does not say so");
    assert_eq!(page.text("output").as_deref(), Some("None"), "a failed run returned nothing");
    assert!(page.text("input").unwrap().contains("fail now"));
    assert!(page.text("error-chain").unwrap().contains("fail now on purpose"), "{:?}", page.text("error-chain"));
    assert_eq!(page.texts("calls").len(), 1);

    let chain_link = page.attribute("[data-test=\"chain-link\"]", "href").unwrap();
    assert_eq!(chain_link, format!("/chains/{}", ended.chain_id));
    let settled = format!(
        "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND chain_id = '{}')",
        ended.chain_id
    );
    eventually(&database.pool, &settled, SOON).await;
    let chain = console.page(&chain_link).await;
    assert!(chain.text("facts").unwrap().contains("began with may_fail at"), "{:?}", chain.text("facts"));
    let tasks = chain.texts("step-task");
    assert_eq!(tasks.first().map(String::as_str), Some("may_fail"), "{tasks:?}");
    assert!(tasks.len() > 1, "the tasks the chain could reach: {tasks:?}");
    assert_eq!(chain.texts("retry").len(), 1, "the failed step can be retried");
    let took = chain.texts("step-took");
    assert!(took[0].ends_with('s') && took.iter().skip(1).all(|took| took == "–"), "only a run takes time: {took:?}");
    let times = chain.texts("chain-times");
    assert!(times[0].starts_with("took ") && times[1].starts_with("tasks in progress for "), "{times:?}");
    assert!(chain.text("cancel-chain").is_none(), "nothing in it is unfinished");
}

#[tokio::test]
async fn cancelling_a_run_previews_then_cancels_it_as_the_person() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 1).await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let run = runs_of(&database, "echo").await[0];
    let path = format!("/runs/{run}/cancel");

    let preview = console.preview(&path, &[]).await;
    assert!(preview.text("effects").unwrap().contains("Would cancel the waiting run of echo."));
    assert_eq!(preview.text("confirm").as_deref(), Some("Cancel the run"));
    assert!(preview.text("facts").unwrap().starts_with("echo for "), "{:?}", preview.text("facts"));

    let done = preview_then_confirm(&database, &console, &path, &[]).await;
    assert!(done.text("state").unwrap().starts_with("cancelled"), "{:?}", done.text("state"));
    assert_eq!(audited(&database, "cancel_run").await, [PERSON]);

    let again = console.preview(&path, &[]).await;
    assert_eq!(again.status, 409, "a finished run cannot be cancelled");
    assert!(again.text("refused").unwrap().starts_with("The run has already finished"));
}

#[tokio::test]
async fn retrying_a_run_that_has_not_finished_is_refused() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 1).await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let run = runs_of(&database, "echo").await[0];
    let before = snapshot(&database).await;

    let refused = console.preview(&format!("/runs/{run}/retry"), &[]).await;
    assert_eq!(refused.status, 409);
    assert!(refused.text("refused").unwrap().starts_with("The run has not finished; cancel it first or wait"));
    assert!(refused.text("confirm-form").is_none(), "nothing to confirm");
    assert_eq!(snapshot(&database).await, before);
}

#[tokio::test]
async fn a_failed_run_is_retried_restarted_and_marked_as_succeeded() {
    let (database, rpc) = fresh_local_rpc().await;
    let console = Console::new(&rpc.base);
    let failed = rpc.start_task("may_fail", Text { text: "fail first".into() }).await.run_id();
    let chain = finished(&database.pool, failed, SOON).await.chain_id;
    all_finished(&database).await;

    let retried = preview_then_confirm(&database, &console, &format!("/runs/{failed}/retry"), &[]).await;
    let retry_path = retried.attribute("[data-test=\"chain-link\"]", "href").unwrap();
    assert_eq!(retry_path, format!("/chains/{chain}"), "the retry runs in the same chain");
    assert_eq!(audited(&database, "retry").await, [PERSON]);
    all_finished(&database).await;

    let page = console.page(&format!("/runs/{failed}")).await;
    assert!(page.attribute("input[name=\"restart_key\"]", "value").is_none(), "no random token inside live section");
    let restart = format!("/runs/{failed}/restart");
    let preview = console.preview(&restart, &[]).await;
    let heading = format!("Restart a new chain from run {}?", &failed.to_string()[28..]);
    assert_eq!(preview.text("heading").as_deref(), Some(heading.as_str()));
    let key = preview.attribute("input[name=\"restart_key\"]", "value").expect("the restart preview carries a key");
    let restarted = preview_then_confirm(&database, &console, &restart, &[("restart_key", &key)]).await;
    let new_chain = restarted.attribute("[data-test=\"chain-link\"]", "href").unwrap();
    assert_ne!(new_chain, format!("/chains/{chain}"), "a restart begins a new chain");
    let starters: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT started_by, actor FROM downbeat.run WHERE chain_id <> $1 AND task_name = 'may_fail'")
            .bind(chain)
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(starters, [("person".to_owned(), Some(PERSON.to_owned()))]);
    let twice = console.act(&restart, &[("restart_key", &key)]).await;
    assert_eq!(
        twice.attribute("[data-test=\"chain-link\"]", "href"),
        Some(new_chain),
        "a confirm posted again starts no second run"
    );
    all_finished(&database).await;

    let mark = format!("/runs/{failed}/mark-succeeded");
    let form = console.page(&mark).await;
    assert_eq!(form.attribute("#output-text", "value").as_deref(), Some(""), "the output's one field, empty");
    assert_eq!(
        form.attribute("#output-text", "name").as_deref(),
        Some("output.text"),
        "named apart from the action's own fields, such as note"
    );
    let typed = [("output.text", "fixed"), ("note", "repaired by hand")];
    let back = console.back(&console.preview(&mark, &typed).await).await;
    let kept = |field: &str| back.attribute(&format!("[data-test=output-form] {field}"), "value");
    assert_eq!((kept("#output-text").as_deref(), kept("#note").as_deref()), (Some("fixed"), Some("repaired by hand")));
    let no_note = console.preview(&mark, &[("output.text", "fixed")]).await;
    assert_eq!(no_note.status, 400);
    assert!(no_note.text("refused").unwrap().starts_with("Marking a run as succeeded needs a note saying why"));
    assert_eq!(no_note.attribute("#output-text", "value").as_deref(), Some("fixed"), "the form again, as typed");

    let fields = [("output.text", "fixed"), ("note", "repaired by hand")];
    let marked = preview_then_confirm(&database, &console, &mark, &fields).await;
    assert!(marked.text("state").unwrap().starts_with("succeeded"), "{:?}", marked.text("state"));
    let (output, note): (serde_json::Value, String) =
        sqlx::query_as("SELECT output, note FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(failed)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((output, note.as_str()), (json!({ "text": "fixed" }), "repaired by hand"));
    assert_eq!(audited(&database, "mark_succeeded").await, [PERSON]);
}

#[tokio::test]
async fn marking_a_serde_only_output_takes_json() {
    let (database, rpc) = fresh_local_rpc().await;
    let console = Console::new(&rpc.base);
    let failed = rpc.start("fails_with_a_serde_only_output", &()).send().await.unwrap().run_id();
    finished(&database.pool, failed, SOON).await;

    let mark = format!("/runs/{failed}/mark-succeeded");
    let form = console.page(&mark).await;
    assert_eq!(form.attribute("#output-json", "name").as_deref(), Some("output_json"), "a JSON box");
    assert!(form.attribute("#output-inserted", "name").is_none(), "no field of its own");

    let typo =
        console.preview(&mark, &[("output_json", r#"{"inserted": 3, "insrted": 4}"#), ("note", "by hand")]).await;
    assert_eq!(typo.status, 422, "{}", typo.html.html());
    let refused = typo.text("refused").unwrap();
    assert!(refused.contains("unknown field(s): insrted"), "{refused}");
    assert_eq!(typo.attribute("[data-test=\"note\"]", "value").as_deref(), Some("by hand"), "the form again, as typed");
    assert_eq!(typo.text("output-json").as_deref(), Some(r#"{"inserted": 3, "insrted": 4}"#), "with its JSON");

    let fields = [("output_json", r#"{"inserted": 3}"#), ("note", "by hand")];
    let marked = preview_then_confirm(&database, &console, &mark, &fields).await;
    assert!(marked.text("state").unwrap().starts_with("succeeded"), "{:?}", marked.text("state"));
    let output: serde_json::Value =
        sqlx::query_scalar("SELECT output FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(failed)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(output, json!({ "inserted": 3 }));
}

#[tokio::test]
async fn check_now_makes_a_waiting_run_due() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 1).await;
    let run = runs_of(&database, "echo").await[0];
    sqlx::query(
        "UPDATE downbeat.run SET queued_because = 'backing_off', run_at = now() + interval '1 hour' WHERE run_id = $1",
    )
    .bind(run)
    .execute(&database.pool)
    .await
    .unwrap();
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);

    assert!(console.page(&format!("/runs/{run}")).await.text("check-now").is_some(), "a waiting run offers it");
    preview_then_confirm(&database, &console, &format!("/runs/{run}/check-now"), &[]).await;
    let due = format!("SELECT run_at <= now() FROM downbeat.run WHERE finished_at IS NULL AND run_id = '{run}'");
    eventually(&database.pool, &due, SOON).await;
    assert_eq!(audited(&database, "check_now").await, [PERSON]);
}

#[tokio::test]
async fn cancelling_a_chain_previews_then_cancels_it_as_the_person() {
    let database = Database::fresh().await;
    seed_queued(&database, "echo", 1).await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let chain = chain_of(&database, runs_of(&database, "echo").await[0]).await;
    let path = format!("/chains/{chain}/cancel");

    assert!(console.page(&format!("/chains/{chain}")).await.text("cancel-chain").is_some());
    let preview = console.preview(&path, &[]).await;
    assert!(preview.text("effects").unwrap().contains("Would cancel 1 unfinished run(s) (echo)"));

    let done = preview_then_confirm(&database, &console, &path, &[]).await;
    assert!(
        done.text("cancelled").unwrap().starts_with(&format!("cancelled By {PERSON} at ")),
        "{:?}",
        done.text("cancelled")
    );
    assert!(done.text("cancel-chain").is_none());
    assert_eq!(audited(&database, "cancel_chain").await, [PERSON]);
}

#[tokio::test]
async fn restarting_a_dry_run_starts_a_dry_run_and_says_so() {
    let (database, rpc) = fresh_local_rpc().await;
    let console = Console::new(&rpc.base);
    let dry = rpc.start("says_if_dry", &()).dry_run().send().await.unwrap().run_id();
    finished(&database.pool, dry, SOON).await;

    let page = console.page(&format!("/runs/{dry}")).await;
    assert!(page.attribute("input[name=\"restart_key\"]", "value").is_none());
    let restart = format!("/runs/{dry}/restart");
    let preview = console.preview(&restart, &[]).await;
    let key = preview.attribute("input[name=\"restart_key\"]", "value").expect("the restart preview carries a key");
    let effects = preview.text("effects").unwrap_or_default();
    assert!(effects.contains("as a dry run"), "{effects}");
    let restarted = preview_then_confirm(&database, &console, &restart, &[("restart_key", &key)]).await;
    assert!(restarted.text("state").unwrap_or_default().contains("Dry run"), "{:?}", restarted.text("state"));
    let dry_runs: Vec<bool> = sqlx::query_scalar("SELECT dry_run FROM downbeat.run WHERE task_name = 'says_if_dry'")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(dry_runs, [true, true], "the restart is a dry run too");
}
