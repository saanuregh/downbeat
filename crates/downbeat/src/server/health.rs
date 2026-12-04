//! Health: answered without a key, as `{"ok": true}`. `/readyz` answers 503 while the database
//! does not, with the error word and sentence an RPC error carries in `data.code` and `message`.

use axum::Json;
use axum::extract::State as Extract;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::http::State;
use crate::rpc::types::ErrorCode;

pub(crate) async fn healthz() -> Json<Value> {
    Json(json!({ "ok": true }))
}

pub(crate) async fn readyz(Extract(state): Extract<State>) -> Response {
    match crate::store::ping(&state.pool).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) => {
            tracing::error!(%error, "a database error in /readyz");
            let (status, code, message) = if crate::rpc::server::is_passing(&error) {
                let message = "the server's database could not answer just now; try again";
                (StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Database, message)
            } else {
                (StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, "the server failed to answer this request")
            };
            (status, Json(json!({ "error": code, "message": message }))).into_response()
        }
    }
}
