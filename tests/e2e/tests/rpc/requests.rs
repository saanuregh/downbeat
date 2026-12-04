//! The RPC's rules for single calls: inputs are checked strictly and for size, and names are looked
//! up as they are.

use crate::support;

use downbeat::rpc::types::ErrorCode;
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use serde_json::{Value, json};
use support::rpc::{input, local_rpc, refusal, refusal_message, start_call};
use support::{Database, SOON, finished};

/// Posts one raw `method` call with `params`; it must be refused as invalid params. Answers its
/// message.
async fn invalid_params(rpc: &support::rpc::Rpc, method: &str, params: &Value) -> String {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
    let (status, answer) = rpc.post_as_caller(&body).await;
    assert_eq!(status, 200, "{method}: {answer}");
    assert_eq!(answer["error"]["code"], -32_602, "{method}: {answer}");
    answer["error"]["message"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn inputs_are_checked_strictly_and_for_size() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    // A field sent as null is not an unknown field.
    let with_null = rpc.start_job_with("echo", input(json!({ "text": "x", "note": null }))).await;
    assert_eq!(finished(&database.pool, with_null.run_id(), SOON).await.status, "succeeded");

    // An unknown field inside a nested value is found and named.
    let nested = json!([{ "text": "a" }, { "text": "b", "typo": 1 }]);
    let refused = rpc.refused(start_call("both", input(&nested))).await;
    assert_eq!(refusal(&refused), (Code::BadInput, Some(ErrorCode::BadInput)), "{refused}");
    assert!(refusal_message(&refused).contains("1.typo"), "{refused}");

    let huge = Text { text: "x".repeat(70 * 1024) };
    let too_large = rpc.refused(start_call("echo", input(&huge))).await;
    assert_eq!(refusal(&too_large), (Code::BadInput, Some(ErrorCode::BadInput)), "{too_large}");
}

#[tokio::test]
async fn a_request_with_a_field_it_does_not_have_is_refused_and_names_it() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    for (method, params, field) in [
        ("jobs.start", json!({ "name": "echo", "request": { "input": { "text": "x" }, "priorty": 5 } }), "priorty"),
        (
            "pauses.add",
            json!({ "kind": "job", "name": "echo",
                    "request": { "note": "n", "until_resumed": true, "untill": null } }),
            "untill",
        ),
        (
            "pauses.add",
            json!({ "kind": "all", "request": { "note": "n", "until_resumed": true, "scope": "all" } }),
            "scope",
        ),
    ] {
        let message = invalid_params(&rpc, method, &params).await;
        assert!(message.contains(&format!("unknown field `{field}`")), "{method}: {message}");
    }
    let changed: i64 =
        sqlx::query_scalar("SELECT (SELECT count(*) FROM downbeat.run) + (SELECT count(*) FROM downbeat.pause)")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(changed, 0, "a refused request changes nothing");
}

#[tokio::test]
async fn an_override_with_a_change_it_does_not_know_is_refused_and_names_it() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let body = json!({ "schedules": ["report"], "date": "2030-01-07", "change": "holiday", "note": "n" });
    let message = invalid_params(&rpc, "overrides.add", &json!({ "request": body })).await;
    assert!(message.contains("unknown variant `holiday`"), "{message}");
    let saved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(saved, 0, "a refused override is not saved");
}

// An override only turns a date off: `times` is refused as an unknown change and nothing is saved.
#[tokio::test]
async fn a_times_override_is_refused_as_an_unknown_change() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let body =
        json!({ "schedules": ["report"], "date": "2030-01-07", "change": "times", "times": ["10:00"], "note": "n" });
    let message = invalid_params(&rpc, "overrides.add", &json!({ "request": body })).await;
    assert!(message.contains("unknown variant `times`"), "{message}");
    let saved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(saved, 0, "a refused override is not saved");
}

#[tokio::test]
async fn a_name_with_a_space_or_a_slash_is_looked_up_as_it_is() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    for name in ["no such job", "no/such?job"] {
        let refused = rpc.refused(Request::JobsGet { name: name.into() }).await;
        assert_eq!(refusal(&refused), (Code::NotFound, Some(ErrorCode::NotFound)), "{name}: {refused}");
        assert!(refused.to_string().contains(name), "{refused}");
    }
}
