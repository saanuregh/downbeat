//! Every way of starting a task takes the same options: here a start for later, from code in the
//! product and from a task. A typed start's `.dry_run()` and `.for_date(…)` on a task that cannot
//! take them fail to compile (`crates/downbeat/tests/compile_fail`).

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::{QueuedBecause, RunStatus, RunView};
use downbeat_e2e::*;
use support::Database;
use support::rpc::local_rpc;

#[tokio::test]
async fn an_in_app_start_can_wait_until_later() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let tasks = InAppClient::connect(definition, &database.url).await.unwrap();

    let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1);
    let started = tasks.start(echo, Text { text: "later".into() }).wait_until(later).await.unwrap();

    let view = rpc.call::<RunView>(Request::RunsGet { id: started.run_id() }).await;
    assert_eq!((view.status, view.queued_because), (RunStatus::Queued, Some(QueuedBecause::ScheduledLater)));
}
