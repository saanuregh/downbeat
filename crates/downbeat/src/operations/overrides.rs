//! Dated overrides of schedules: the list, adding one date's override to some schedules, and
//! removing one.

use crate::rpc::types::{AuditAction, Done, OverrideRequest, OverrideView, Page};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::json;

use super::{Acted, Actor, Error, Mode, Operations, bad_cursor, known_schedule, page_of, page_size};
use crate::schedule::plan::ScheduleOverride;
use crate::schedule::{DayPlan, plan};
use crate::store::overrides::{self, OverrideRow};
use crate::store::{audit, schedules};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OverridesQuery {
    /// Only the overrides of this date.
    pub(crate) date: Option<NaiveDate>,
    pub(crate) limit: Option<i64>,
    pub(crate) cursor: Option<String>,
}

/// From 30 days ago on, by date and then schedule, which is unique. The unique index on (schedule,
/// date) finds each visible schedule's rows; overrides are made by people, so sorting the few found
/// is cheap.
pub(crate) async fn overrides(ops: &Operations, query: &OverridesQuery) -> Result<Page<OverrideView>, Error> {
    let visible: Vec<&str> = ops.registry.schedules.values().map(|schedule| schedule.name.as_str()).collect();
    let size = page_size(query.limit);
    let after = query.cursor.as_deref().map(override_cursor).transpose()?;
    let rows = overrides::page(&ops.pool, &visible, query.date, after.as_ref(), size + 1).await?;
    let items = rows.into_iter().map(override_view).collect();
    Ok(page_of(items, size, |view: &OverrideView| format!("{}/{}", view.date, view.schedule)))
}

/// The date and schedule an overrides cursor holds, written `2030-01-07/report`.
fn override_cursor(text: &str) -> Result<(NaiveDate, String), Error> {
    let (date, schedule) = text.split_once('/').ok_or_else(bad_cursor)?;
    Ok((date.parse().map_err(|_| bad_cursor())?, schedule.to_owned()))
}

fn override_view(row: OverrideRow) -> OverrideView {
    OverrideView {
        override_id: row.override_id,
        schedule: row.schedule,
        date: row.date,
        change: row.change,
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
    for name in &request.schedules {
        let schedule = known_schedule(&ops.registry, name)?;
        let overrides =
            overrides::of_schedule(&ops.pool, name).await?.into_iter().map(ScheduleOverride::from).collect::<Vec<_>>();
        let (before, _) =
            plan::plan_for(&ops.registry, schedule, &overrides, request.date).await.map_err(Error::RuleFailed)?;
        let before = schedule.occurrences_on(request.date, &before);
        let after = schedule.occurrences_on(request.date, &DayPlan::Off(request.note.clone()));
        effects.push(format!("{name} on {}: {} occurrence(s) instead of {}.", request.date, after.len(), before.len()));
    }
    if mode == Mode::Preview {
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    let mut ids = Vec::new();
    for name in &request.schedules {
        let id = overrides::save(&mut transaction, name, request.date, request.change, &request.note, by).await?;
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
            json!({ "date": request.date, "change": request.change, "note": request.note }),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(Acted::Done(Done { message: effects.join(" "), ids, ..Done::default() }))
}

/// Removes an override, restoring the schedule's usual times on its date.
pub(crate) async fn remove_override(ops: &Operations, actor: &Actor, mode: Mode, id: i64) -> Result<Acted, Error> {
    let row =
        overrides::get(&ops.pool, id).await?.ok_or_else(|| Error::NotFound(format!("there is no override {id}")))?;
    known_schedule(&ops.registry, &row.schedule)?;
    if mode == Mode::Preview {
        return Ok(Acted::preview(
            vec![format!("Would restore {}'s usual times on {}.", row.schedule, row.date)],
            Vec::new(),
        ));
    }
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    overrides::remove(&mut transaction, id).await?;
    schedules::due_now(&mut transaction, &row.schedule).await?;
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
    Ok(Acted::done("The override is removed.", None, Some(id)))
}
