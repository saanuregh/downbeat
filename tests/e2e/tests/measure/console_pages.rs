//! Every console page, and the live section a page re-fetches, over a month of history: the time
//! of one request and the statements it runs.

use downbeat::rpc::Request;
use downbeat::rpc::types::{Page, RunView, RunsQuery, TaskView};

use super::{HISTORY_DAYS, RUNS_A_DAY, measure_calls};
use crate::support::console::Console;
use crate::support::rpc::local_rpc_without_worker;
use crate::support::{Database, seed_history};

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn console_pages_over_a_month_of_history() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let rpc = local_rpc_without_worker(&database).await;
    let tasks: Vec<TaskView> = rpc.client.call_as(Request::TasksList {}).await.unwrap();
    let tasks: Vec<String> = tasks.into_iter().map(|task| task.name).collect();
    seed_history(&database, &tasks, HISTORY_DAYS, RUNS_A_DAY).await;
    let history = format!("{} runs of {} tasks over {HISTORY_DAYS} days", HISTORY_DAYS * RUNS_A_DAY, tasks.len());
    let newest: Page<RunView> = rpc.client.call_as(Request::RunsList(RunsQuery::new().limit(1))).await.unwrap();
    let run = &newest.items[0];
    let console = Console::new(&rpc.base);

    let pages = [
        "/".to_owned(),
        "/tasks".to_owned(),
        "/tasks/noop".to_owned(),
        "/tasks/noop/start".to_owned(),
        "/runs".to_owned(),
        "/runs?task=noop".to_owned(),
        "/runs?status=failed".to_owned(),
        format!("/runs/{}", run.run_id),
        format!("/chains/{}", run.chain_id),
        "/pipelines".to_owned(),
        "/pipelines/basics".to_owned(),
        "/queues".to_owned(),
        "/calendar".to_owned(),
        "/report".to_owned(),
        "/report?days=30".to_owned(),
        "/audit".to_owned(),
    ];
    for path in &pages {
        measure_calls(&database, &format!("GET {path}, {history}"), 50, async || {
            console.page(path).await;
        })
        .await;
    }
    // `DOWNBEAT_LOCAL` needs no session, so a plain client stands in for `live.js`.
    let client = reqwest::Client::new();
    let run_page = format!("/runs/{}", run.run_id);
    for path in ["/", "/tasks/noop", "/queues", "/runs", run_page.as_str()] {
        measure_calls(&database, &format!("GET {path} as a live refresh, {history}"), 50, async || {
            let response =
                client.get(format!("{}{path}", rpc.base)).header("X-Downbeat-Partial", "1").send().await.unwrap();
            assert_eq!(response.status(), 200);
            response.bytes().await.unwrap();
        })
        .await;
    }
}
