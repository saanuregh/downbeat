//! Health and version: answered without a token.

use axum::Json;
use axum::extract::State as Extract;
use downbeat_api::API_VERSION;
use downbeat_api::types::{Health, Version};
use downbeat_api::with_defaults;

use crate::api::State;
use crate::api::error::ApiFailure;

pub(crate) async fn healthz() -> Json<Health> {
    Json(with_defaults!(Health { ok: true, api: API_VERSION }))
}

pub(crate) async fn readyz(Extract(state): Extract<State>) -> Result<Json<Health>, ApiFailure> {
    crate::store::ping(&state.pool).await?;
    Ok(Json(with_defaults!(Health { ok: true, api: API_VERSION })))
}

pub(crate) async fn version() -> Json<Version> {
    Json(with_defaults!(Version { api: API_VERSION, engine: env!("CARGO_PKG_VERSION").to_owned() }))
}
