//! A task with several links (`.after` then `.or_after`): each chain creates its child through
//! the link its parents are in, a false `.when` skips the child as `link_not_taken`, and a start by
//! hand has no link to hold it back. `rolls_up` follows `first_writer`, or `second_writer` when it
//! wrote rows, mapped to `rolled …`; `tallies`, which takes no input, follows that `.when` unmapped.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::{ChainView, PipelineView};
use downbeat_e2e::chain_tasks::{first_writer, rolls_up, second_writer};
use downbeat_e2e::*;
use serde_json::{Value, json};
use support::rpc::local_rpc;
use support::{App, Database, Finished, SOON, eventually, finished};
use uuid::Uuid;

/// The one run of `rolls_up` in this chain once it has finished, with its stored input and the
/// tasks of its parent runs.
async fn rollup_in(database: &Database, chain: Uuid) -> (Finished, Option<Value>, Vec<String>) {
    finished_in(database, "rolls_up", chain).await
}

/// The one run of `task` in this chain once it has finished, with its stored input and the tasks
/// of its parent runs.
async fn finished_in(database: &Database, task: &str, chain: Uuid) -> (Finished, Option<Value>, Vec<String>) {
    let one_finished =
        format!("SELECT count(*) = 1 FROM downbeat.run_history WHERE task_name = '{task}' AND chain_id = '{chain}'");
    eventually(&database.pool, &one_finished, SOON).await;
    let run: Finished = sqlx::query_as("SELECT * FROM downbeat.run_history WHERE task_name = $1 AND chain_id = $2")
        .bind(task)
        .bind(chain)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let (input, parents): (Option<Value>, Vec<String>) = sqlx::query_as(
        "SELECT h.input, ARRAY(SELECT p.task_name FROM downbeat.run_history p WHERE p.run_id = ANY(h.parents))
           FROM downbeat.run_history h WHERE h.run_id = $1",
    )
    .bind(run.run_id)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    (run, input, parents)
}

/// How many runs of `rolls_up`, finished or not, the chain holds.
async fn rollups_in(database: &Database, chain: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE task_name = 'rolls_up' AND chain_id = $1)
              + (SELECT count(*) FROM downbeat.run_history WHERE task_name = 'rolls_up' AND chain_id = $1)",
    )
    .bind(chain)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

/// Waits for a writer's run, which must succeed.
async fn written(database: &Database, run: Uuid) -> Finished {
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    ended
}

fn text(text: &str) -> Text {
    Text { text: text.into() }
}

#[tokio::test]
async fn each_writers_chain_creates_its_own_rollup_with_its_own_input() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let rpc = local_rpc(&database).await;

    let first = written(&database, client.start(first_writer, text("nse")).await.unwrap().run_id()).await;
    let second = written(&database, client.start(second_writer, text("bse")).await.unwrap().run_id()).await;
    assert_ne!(first.chain_id, second.chain_id, "each writer begins a chain of its own");

    let (rollup, input, parents) = rollup_in(&database, first.chain_id).await;
    assert_eq!((rollup.status.as_str(), rollup.started_by.as_str()), ("succeeded", "link"), "{rollup:?}");
    assert_eq!(input, Some(json!({ "text": "nse" })), "after first_writer, unmapped");
    assert_eq!(parents, ["first_writer"]);

    let (rollup, input, parents) = rollup_in(&database, second.chain_id).await;
    assert_eq!((rollup.status.as_str(), rollup.started_by.as_str()), ("succeeded", "link"), "{rollup:?}");
    assert_eq!(input, Some(json!({ "text": "rolled bse" })), "after second_writer, mapped");
    assert_eq!(parents, ["second_writer"]);
    assert_eq!(rollups_in(&database, first.chain_id).await, 1);
    assert_eq!(rollups_in(&database, second.chain_id).await, 1);

    let chain: ChainView = rpc.call(Request::ChainsGet { id: second.chain_id }).await;
    let node = chain.nodes.iter().find(|node| node.task == "rolls_up").unwrap();
    assert_eq!(node.parents, ["second_writer"], "the chain shows the link that created the child");
    let pipeline: PipelineView = rpc.call(Request::PipelinesGet { name: "chain_rules".into() }).await;
    let node = pipeline.tasks.iter().find(|node| node.task == "rolls_up").unwrap();
    let links: Vec<(Vec<String>, Option<String>)> =
        node.links.iter().map(|link| (link.parents.clone(), link.when.clone())).collect();
    assert_eq!(
        links,
        [(vec!["first_writer".to_owned()], None), (vec!["second_writer".to_owned()], Some("wrote_rows".to_owned()))]
    );
    assert_eq!(node.parents, ["first_writer", "second_writer"]);
}

#[tokio::test]
async fn a_false_when_skips_the_child_and_another_link_still_fires() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let without_rows = written(&database, client.start(second_writer, text("empty day")).await.unwrap().run_id()).await;
    let full = written(&database, client.start(first_writer, text("empty but first")).await.unwrap().run_id()).await;

    let (skipped, input, parents) = rollup_in(&database, without_rows.chain_id).await;
    assert_eq!(
        (skipped.status.as_str(), skipped.skipped_because.as_deref(), skipped.failed_because.as_deref()),
        ("skipped", Some("link_not_taken"), None),
        "the map, which panics on this text, was never called: {skipped:?}"
    );
    assert_eq!(skipped.reason, "Skipped: after second_writer, wrote_rows was false.");
    assert_eq!((input, parents), (None, vec!["second_writer".to_owned()]), "no input was built");

    let (rollup, input, _) = rollup_in(&database, full.chain_id).await;
    assert_eq!(rollup.status, "succeeded", "the link after first_writer has no .when: {rollup:?}");
    assert_eq!(input, Some(json!({ "text": "empty but first" })));
}

#[tokio::test]
async fn when_runs_before_map_and_the_map_sees_only_what_passed() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let refused = written(&database, client.start(second_writer, text("empty")).await.unwrap().run_id()).await;
    let passed = written(&database, client.start(second_writer, text("rows")).await.unwrap().run_id()).await;

    let (skipped, _, _) = rollup_in(&database, refused.chain_id).await;
    assert_eq!(skipped.skipped_because.as_deref(), Some("link_not_taken"), "{skipped:?}");
    let (rollup, input, _) = rollup_in(&database, passed.chain_id).await;
    assert_eq!(rollup.status, "succeeded", "{rollup:?}");
    assert_eq!(input, Some(json!({ "text": "rolled rows" })));
    assert_eq!(rollup.output, Some(json!({ "text": "rolled rows" })));
}

#[tokio::test]
async fn a_start_by_hand_is_not_held_back_by_a_links_when() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(rolls_up, text("empty by hand")).await.unwrap().run_id();
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!((ended.status.as_str(), ended.started_by.as_str()), ("succeeded", "client"), "{ended:?}");
    assert_eq!(ended.output, Some(json!({ "text": "empty by hand" })));
}

#[tokio::test]
async fn a_child_without_input_follows_a_when_without_map() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let full = written(&database, client.start(second_writer, text("nse")).await.unwrap().run_id()).await;
    let without_rows = written(&database, client.start(second_writer, text("empty day")).await.unwrap().run_id()).await;

    let (tally, input, _) = finished_in(&database, "tallies", full.chain_id).await;
    assert_eq!((tally.status.as_str(), tally.started_by.as_str()), ("succeeded", "link"), "{tally:?}");
    assert_eq!(input, Some(Value::Null), "nothing is handed over");

    let (skipped, ..) = finished_in(&database, "tallies", without_rows.chain_id).await;
    assert_eq!(
        (skipped.status.as_str(), skipped.skipped_because.as_deref()),
        ("skipped", Some("link_not_taken")),
        "the rule still tests what second_writer handed over: {skipped:?}"
    );
}
