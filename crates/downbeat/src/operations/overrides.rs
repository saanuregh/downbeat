//! Dated overrides of schedules: the list, adding one date's override to some schedules, and
//! removing one.

use crate::rpc::types::{AuditAction, Done, OverrideRequest, OverrideView, Page, PageRequest};
use jiff::civil::Date;
use serde_json::json;

use super::{Acted, Actor, Error, Mode, Operations, bad_cursor, done, known_schedule, page_of, page_size};
use crate::schedule::{DayPlan, plan};
use crate::store::overrides::{self, OverrideRow};
use crate::store::{audit, schedules};

/// From 30 days ago on, by date and then schedule, which is unique. The unique index on (schedule,
/// date) finds each visible schedule's rows; overrides are made by people, so sorting the few found
/// is cheap. With `date`, only the overrides of that date.
pub(crate) async fn overrides(
    ops: &Operations,
    date: Option<Date>,
    page: &PageRequest,
) -> Result<Page<OverrideView>, Error> {
    let visible: Vec<&str> = ops.registry.schedules.values().map(|schedule| schedule.name.as_str()).collect();
    let size = page_size(page);
    let after = page.cursor.as_deref().map(override_cursor).transpose()?;
    let rows = overrides::page(&ops.pool, &visible, date, after.as_ref(), size + 1).await?;
    let items = rows.into_iter().map(override_view).collect();
    Ok(page_of(items, size, |view: &OverrideView| format!("{}/{}", view.date, view.schedule)))
}

/// The date and schedule an overrides cursor holds, written `2030-01-07/report`.
fn override_cursor(text: &str) -> Result<(Date, String), Error> {
    let (date, schedule) = text.split_once('/').ok_or_else(bad_cursor)?;
    Ok((date.parse().map_err(|_| bad_cursor())?, schedule.to_owned()))
}

fn override_view(row: OverrideRow) -> OverrideView {
    OverrideView {
        override_id: row.override_id,
        schedule: row.schedule,
        date: row.date,
        note: row.note,
        created_by: row.created_by,
    }
}

/// Turns one date of some schedules off. Applied, it answers the new overrides' ids.
pub(crate) async fn add_override(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    request: OverrideRequest,
) -> Result<Acted, Error> {
    if request.note.trim().is_empty() {
        return Err(Error::BadRequest("an override needs a note saying why".to_owned()));
    }
    if request.schedules.is_empty() {
        return Err(Error::BadRequest("name at least one schedule".to_owned()));
    }
    let mut effects = Vec::new();
    // A name given twice is one schedule, whose rules are asked once.
    let mut given = std::collections::HashSet::new();
    let mut names: Vec<&str> = request.schedules.iter().map(String::as_str).collect();
    names.retain(|name| given.insert(*name));
    let all_overrides = overrides::in_range(&ops.pool, &names, request.date, request.date).await?;
    for name in &names {
        let schedule = known_schedule(&ops.registry, name)?;
        let (before, _) =
            plan::plan_for(&ops.registry, schedule, &all_overrides, request.date).map_err(Error::RuleFailed)?;
        let before = schedule.occurrences_on(request.date, &before);
        let after = schedule.occurrences_on(request.date, &DayPlan::Off(request.note.clone()));
        effects.push(format!("{name} on {}: {} occurrence(s) instead of {}.", request.date, after.len(), before.len()));
    }
    if mode == Mode::Preview {
        return Ok(Acted::preview(effects, Vec::new()));
    }
    names.sort_unstable();
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    let mut ids = Vec::new();
    for name in names {
        let id = overrides::save(&mut transaction, name, request.date, &request.note, by).await?;
        ids.push(id);
        // Saving an override marks the schedule due, so its next time is worked out again.
        schedules::due_now(&mut transaction, name).await?;
        audit::record(
            &mut transaction,
            by,
            AuditAction::AddOverride,
            None,
            None,
            Some(name),
            json!({ "date": request.date, "note": request.note }),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(Acted::Done(Done { message: effects.join(" "), ids, ..Done::default() }))
}

/// One override, by id.
#[cfg(feature = "console")]
pub(crate) async fn an_override(ops: &Operations, id: i64) -> Result<OverrideView, Error> {
    Ok(override_view(stored(ops, id).await?))
}

async fn stored(ops: &Operations, id: i64) -> Result<OverrideRow, Error> {
    overrides::get(&ops.pool, id).await?.ok_or_else(|| gone(id))
}

fn gone(id: i64) -> Error {
    Error::NotFound(format!("there is no override {id}"))
}

/// Removes an override, restoring the schedule's usual times on its date. An override of a
/// schedule this build no longer has is removed too, so one left by a removed schedule can be
/// cleared.
pub(crate) async fn remove_override(ops: &Operations, actor: &Actor, id: i64) -> Result<Done, Error> {
    let row = stored(ops, id).await?;
    let known = ops.registry.schedules.contains_key(&row.schedule);
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    // Another removal may have taken it since it was read; only the one that removes it is audited.
    if !overrides::remove(&mut transaction, id).await? {
        return Err(gone(id));
    }
    if known {
        schedules::due_now(&mut transaction, &row.schedule).await?;
    }
    audit::record(
        &mut transaction,
        by,
        AuditAction::RemoveOverride,
        None,
        None,
        Some(&row.schedule),
        json!({ "date": row.date }),
    )
    .await?;
    transaction.commit().await?;
    Ok(done("The override is removed.", None, Some(id)))
}
