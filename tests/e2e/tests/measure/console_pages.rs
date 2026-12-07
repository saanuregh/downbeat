//! Every console page, and the live section a page re-fetches, over a month of history: the time
//! of one request and the statements it runs.

use downbeat::rpc::Request;
use downbeat::rpc::types::{JobView, Page, RunView, RunsQuery};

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
    let jobs: Vec<JobView> = rpc.client.call_as(Request::JobsList {}).await.unwrap();
    let jobs: Vec<String> = jobs.into_iter().map(|job| job.name).collect();
    seed_history(&database, &jobs, HISTORY_DAYS, RUNS_A_DAY).await;
    let history = format!("{} runs of {} jobs over {HISTORY_DAYS} days", HISTORY_DAYS * RUNS_A_DAY, jobs.len());
    let newest: Page<RunView> = rpc.client.call_as(Request::RunsList(RunsQuery::new().limit(1))).await.unwrap();
    let run = &newest.items[0];
    let console = Console::new(&rpc.base);

    let pages = [
        "/".to_owned(),
        "/jobs".to_owned(),
        "/jobs/noop".to_owned(),
        "/jobs/noop/start".to_owned(),
        "/runs".to_owned(),
        "/runs?job=noop".to_owned(),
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
    // `DOWNBEAT_LOCAL` needs no session, so a plain client stands in for htmx.
    let htmx = reqwest::Client::new();
    for path in ["/", "/queues", "/runs"] {
        measure_calls(&database, &format!("GET {path} as an htmx refresh, {history}"), 50, async || {
            let response = htmx.get(format!("{}{path}", rpc.base)).header("HX-Request", "true").send().await.unwrap();
            assert_eq!(response.status(), 200);
            response.bytes().await.unwrap();
        })
        .await;
    }
}
