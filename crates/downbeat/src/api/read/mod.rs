//! The read endpoints. Every list is bounded and paged in the database.

mod calendar;
mod jobs;
mod operations;
mod report;
mod runs;

pub(crate) use calendar::{calendar, overrides, schedules};
pub(crate) use jobs::{chain, job, jobs, pipeline, pipelines};
pub(crate) use operations::{audit, backfills, pauses, queues};
pub(crate) use report::report;
pub(crate) use runs::{run, runs};

use axum::Json;
use axum::extract::State as Extract;
use downbeat_api::API_VERSION;
use downbeat_api::types::{Health, Page, Version};
use downbeat_api::with_defaults;

use crate::api::State;
use crate::api::error::Failure;

/// The most items one page returns.
const MAX_PAGE: i64 = 200;

/// How many items a page holds: `limit`, or 50, and never more than [`MAX_PAGE`].
fn page_size(limit: Option<i64>) -> i64 {
    limit.unwrap_or(50).clamp(1, MAX_PAGE)
}

/// A page of `items`, which were fetched with one more than `size` so that the extra one says
/// another page follows; the next page then starts after the cursor of this page's last item.
fn page_of<T>(mut items: Vec<T>, size: i64, cursor: impl Fn(&T) -> String) -> Page<T> {
    let size = usize::try_from(size).unwrap_or(0);
    let more = items.len() > size;
    items.truncate(size);
    let next_cursor = if more { items.last().map(cursor) } else { None };
    with_defaults!(Page { items, next_cursor })
}

/// The id a list's cursor holds, for a list ordered by its id.
fn id_cursor(text: &str) -> Result<i64, Failure> {
    text.parse().map_err(|_| Failure::bad_request("the cursor is not one this API returned"))
}

pub(crate) async fn healthz() -> Json<Health> {
    Json(with_defaults!(Health { ok: true, api: API_VERSION }))
}

pub(crate) async fn readyz(Extract(state): Extract<State>) -> Result<Json<Health>, Failure> {
    sqlx::query("SELECT 1").execute(&state.pool).await?;
    Ok(Json(with_defaults!(Health { ok: true, api: API_VERSION })))
}

pub(crate) async fn version() -> Json<Version> {
    Json(with_defaults!(Version { api: API_VERSION, engine: env!("CARGO_PKG_VERSION").to_owned() }))
}
