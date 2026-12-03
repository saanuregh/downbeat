//! The audit trail: `GET /audit`.

use axum::Json;
use axum::extract::{Extension, Query, State as Extract};
use downbeat_api::Scope;
use downbeat_api::types::{AuditEntry, Page};
use downbeat_api::with_defaults;
use serde::Deserialize;

use super::{id_cursor, page_of, page_size};
use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::Answer;
use crate::store::audit;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    limit: Option<i64>,
    /// The previous page's `next_cursor`, as every list takes it.
    cursor: Option<String>,
}

pub(crate) async fn audit(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<AuditQuery>,
) -> Answer<Page<AuditEntry>> {
    caller.require(Scope::Read)?;
    let size = page_size(query.limit);
    let before = query.cursor.as_deref().map(id_cursor).transpose()?;
    let rows = audit::page(&state.pool, before, size + 1).await?;
    let items: Vec<AuditEntry> = rows
        .into_iter()
        .map(|row| {
            with_defaults!(AuditEntry {
                audit_id: row.audit_id,
                at: row.at,
                actor: row.actor,
                action: row.action,
                job: row.job_name,
                run_id: row.run_id,
                schedule: row.schedule,
                detail: row.detail,
            })
        })
        .collect();
    Ok(Json(page_of(items, size, |entry| entry.audit_id.to_string())))
}
