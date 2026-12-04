//! The audit trail.

use crate::rpc::types::{AuditEntry, Page};

use super::{Error, Operations, id_cursor, page_of, page_size};
use crate::store::audit;

/// A page of the audit, newest first; `cursor` is the previous page's `next_cursor`.
pub(crate) async fn audit(
    ops: &Operations,
    limit: Option<i64>,
    cursor: Option<&str>,
) -> Result<Page<AuditEntry>, Error> {
    let size = page_size(limit);
    let before = cursor.map(id_cursor).transpose()?;
    let rows = audit::page(&ops.pool, before, size + 1).await?;
    let items: Vec<AuditEntry> = rows
        .into_iter()
        .map(|row| AuditEntry {
            audit_id: row.audit_id,
            at: row.at,
            actor: row.actor,
            action: row.action,
            job: row.job_name,
            run_id: row.run_id,
            schedule: row.schedule,
            detail: row.detail,
        })
        .collect();
    Ok(page_of(items, size, |entry| entry.audit_id.to_string()))
}
