//! The audit trail.

use crate::rpc::types::{AuditEntry, Page, PageRequest};

use super::{Error, Operations, id_cursor, page_of, page_size};
use crate::store::audit::{self, AuditFilters};

/// A page of the audit entries that `filters` keep, newest first.
pub(crate) async fn audit(
    ops: &Operations,
    filters: &AuditFilters,
    page: &PageRequest,
) -> Result<Page<AuditEntry>, Error> {
    let size = page_size(page);
    let before = page.cursor.as_deref().map(id_cursor).transpose()?;
    let rows = audit::page(&ops.pool, filters, before, size + 1).await?;
    let items: Vec<AuditEntry> = rows
        .into_iter()
        .map(|row| AuditEntry {
            audit_id: row.audit_id,
            at: row.at,
            actor: row.actor,
            action: row.action,
            task: row.task_name,
            run_id: row.run_id,
            schedule: row.schedule,
            detail: row.detail,
        })
        .collect();
    Ok(page_of(items, size, |entry| entry.audit_id.to_string()))
}
