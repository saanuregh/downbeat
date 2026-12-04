//! The RPC's limits on what a caller may send: the body size, and an idempotency key that belongs
//! to one caller and job.

use crate::support;

use downbeat::rpc::types::Started;
use downbeat::rpc::{Client, Request};
use serde_json::json;
use support::Database;
use support::rpc::{input, keyed_rpc, keyed_rpc_with_callers, new_key};

#[tokio::test]
async fn a_body_over_256_kib_is_too_large() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "jobs.start",
        "params": { "name": "echo", "request": { "input": { "text": "x".repeat(300 * 1024) } } },
    });

    let (status, answer) = rpc.post_as_caller(&call.to_string()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["error"]["code"], -32_600, "{answer}");
    assert_eq!(answer["error"]["data"]["code"], "too_large", "{answer}");
}

// Rule 14.16: an idempotency key belongs to one caller and job.
#[tokio::test]
async fn an_idempotency_key_is_scoped_to_its_caller_and_job() {
    let database = Database::fresh().await;
    database.hold("echo").await;
    database.hold("shout").await;
    let (portal_key, portal_hash) = new_key();
    let rpc =
        keyed_rpc_with_callers(&database, &format!("[[caller]]\nname = \"portal\"\nkey_sha256 = \"{portal_hash}\"\n"))
            .await;
    let portal = Client::new(&rpc.base, portal_key);
    let start = |client: &Client, job: &'static str| {
        let client = client.clone();
        async move {
            let request = Request::JobsStart {
                name: job.into(),
                request: input(json!({ "text": "x" })).even_if_queued(),
                idempotency_key: Some("shared".into()),
                preview: false,
            };
            client.call_as::<Started>(request).await.unwrap()
        }
    };

    let first = start(&rpc.client, "echo").await;
    let other_job = start(&rpc.client, "shout").await;
    let other_caller = start(&portal, "echo").await;
    for started in [first, other_job, other_caller] {
        assert!(!matches!(started, Started::Repeated(_)), "{started:?}");
    }
    assert_ne!(first.run_id(), other_job.run_id(), "the same key for another job starts its own run");
    assert_ne!(first.run_id(), other_caller.run_id(), "the same key under another caller starts its own run");

    let again = start(&rpc.client, "echo").await;
    assert_eq!(again, Started::Repeated(first.run_id()));
}
