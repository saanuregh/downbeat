//! The client's methods that no other test reaches: reading the pause of everything, and the runs
//! list's typed filters.

mod support;

use downbeat_client::types::{PauseRequest, RunStatus, RunsQuery};
use downbeat_e2e::*;
use support::{Database, SOON, finished, with_api};

#[tokio::test]
async fn the_pause_of_everything_can_be_read() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    assert_eq!(client.everything_paused().await.unwrap(), None);

    client.pause_everything(&PauseRequest::new("maintenance").until_resumed()).await.unwrap();
    let paused = client.everything_paused().await.unwrap().expect("everything is paused");
    assert_eq!((paused.by.as_str(), paused.note.as_str()), ("local", "maintenance"));

    client.resume_everything().await.unwrap();
    assert_eq!(client.everything_paused().await.unwrap(), None);
}

#[tokio::test]
async fn runs_filters_by_status_and_an_input_with_special_characters() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let tricky = client.start("echo", &Text { text: "a&b c=d".into() }).send().await.unwrap().run_id();
    let plain = client.start("echo", &Text { text: "plain".into() }).send().await.unwrap().run_id();
    finished(&database.pool, tricky, SOON).await;
    finished(&database.pool, plain, SOON).await;

    let query = RunsQuery::new().job("echo").status(RunStatus::Succeeded).input("text", "a&b c=d");
    let page = client.runs(&query).await.unwrap();
    let found: Vec<_> = page.items.iter().map(|run| run.run_id).collect();
    assert_eq!(found, [tricky]);

    let first = client.runs(&RunsQuery::new().job("echo").limit(1)).await.unwrap();
    let cursor = first.next_cursor.clone().expect("a second page");
    let second = client.runs(&RunsQuery::new().job("echo").limit(1).cursor(cursor)).await.unwrap();
    assert_ne!(first.items[0].run_id, second.items[0].run_id);
}
