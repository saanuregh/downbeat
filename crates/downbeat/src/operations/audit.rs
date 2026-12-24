//! The audit trail.

use crate::rpc::types::{AuditEntry, Page, PageRequest};
use jiff::Timestamp;

use super::{Error, Operations, bad_cursor, id_cursor, page_of, page_size};
use crate::store::audit::{self, AuditCursor, AuditFilters};

fn parse_cursor(text: &str) -> Result<AuditCursor, Error> {
    if let Some((micros, id)) = text.split_once('_') {
        let micros: i64 = micros.parse().map_err(|_| bad_cursor())?;
        let at = Timestamp::from_microsecond(micros).map_err(|_| bad_cursor())?;
        let id: i64 = id.parse().map_err(|_| bad_cursor())?;
        return Ok(AuditCursor::AtId(at, id));
    }
    Ok(AuditCursor::LegacyId(id_cursor(text)?))
}

/// A page of the audit entries that `filters` keep, newest first.
pub(crate) async fn audit(
    ops: &Operations,
    filters: &AuditFilters,
    page: &PageRequest,
) -> Result<Page<AuditEntry>, Error> {
    let size = page_size(page);
    let before = page.cursor.as_deref().map(parse_cursor).transpose()?;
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
    Ok(page_of(items, size, |entry| format!("{}_{}", entry.at.as_microsecond(), entry.audit_id)))
}
