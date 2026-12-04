//! Rule 14.17: a preview makes the same input checks as the real request, so each refuses the
//! same input with the same error.

use crate::support;

use downbeat::rpc::types::{ErrorCode, MarkSucceededRequest, StartRequest, Started};
use downbeat::rpc::{Code, Request};
use serde_json::json;
use support::rpc::{Rpc, keyed_rpc, refusal};
use support::{Database, SOON, finished};

type Refusal = (Code, Option<ErrorCode>);

/// How the preview of a request, and the request itself, are refused: `request` writes the call
/// with its `preview` flag.
async fn both_refusals(rpc: &Rpc, request: impl Fn(bool) -> Request) -> (Refusal, Refusal) {
    let preview = refusal(&rpc.refused(request(true)).await);
    let real = refusal(&rpc.refused(request(false)).await);
    (preview, real)
}

const BAD_INPUT: Refusal = (Code::BadInput, Some(ErrorCode::BadInput));

#[tokio::test]
async fn a_start_preview_refuses_an_input_that_does_not_decode() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let start = |preview| Request::JobsStart {
        name: "echo".into(),
        request: StartRequest::new(json!({ "text": 5 })),
        idempotency_key: None,
        preview,
    };
    assert_eq!(both_refusals(&rpc, start).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}

#[tokio::test]
async fn a_mark_as_succeeded_preview_refuses_an_output_that_does_not_fit() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let request = StartRequest::new(json!({ "text": "fail on purpose" }));
    let start = Request::JobsStart { name: "may_fail".into(), request, idempotency_key: None, preview: false };
    let run = rpc.call::<Started>(start).await.run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "failed");

    let mark = |preview| Request::RunsMarkSucceeded {
        id: run,
        request: MarkSucceededRequest::new("fixed by hand").output(json!({ "text": 5 })),
        preview,
    };
    assert_eq!(both_refusals(&rpc, mark).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}
