//! Dated overrides of schedules: the list, adding one date's override to some schedules, and
//! removing one.

use std::collections::{BTreeSet, HashSet};

use crate::rpc::types::{Done, OverrideRequest, OverrideView, Page, PageRequest};
use jiff::civil::Date;
use serde_json::json;

use super::{
    Acted, Error, Mode, Operations, Permit, bad_cursor, done, known_schedule, no_schedule, page_of, page_size,
};
use crate::access::Action;
use crate::schedule::DayTimes;
use crate::schedule::plan::{self, PlannedDay};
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

pub(crate) fn override_view(row: OverrideRow) -> OverrideView {
    OverrideView {
        override_id: row.override_id,
        schedule: row.schedule,
        date: row.date,
        note: row.note,
        created_by: row.created_by,
    }
}

/// What turning `date` off does to each of `schedules`, a sentence each: how many of its times are still to
/// come, and how many tasks start after it. Refuses no schedule, and one this build does not have.
pub(crate) async fn effects(ops: &Operations, date: Date, schedules: &[String]) -> Result<Vec<String>, Error> {
    if schedules.is_empty() {
        return Err(Error::BadRequest("name at least one schedule".to_owned()));
    }
    // A name given twice is one schedule, whose rules are asked once; validate every schedule
    // before reading Postgres so an unknown schedule costs zero round trips.
    let mut given = HashSet::new();
    let mut chosen = Vec::new();
    for name in schedules.iter().map(String::as_str) {
        if given.insert(name) {
            chosen.push(known_schedule(&ops.registry, name)?);
        }
    }
    let names: Vec<&str> = chosen.iter().map(|schedule| schedule.name.as_str()).collect();
    let (overrides, now) =
        tokio::try_join!(overrides::in_range(&ops.pool, &names, date, date), crate::store::database_now(&ops.pool))?;
    let mut effects = Vec::new();
    for schedule in chosen {
        let name = schedule.name.as_str();
        let (all, left) = match plan::plan_day(&ops.registry, schedule, &overrides, date).map_err(Error::RuleFailed)? {
            PlannedDay::Runs { times, .. } => {
                let day_times = DayTimes::new(&schedule.zone, date, &times);
                (day_times.len(), day_times.count_after(now))
            }
            PlannedDay::Off { .. } => (0, 0),
        };
        let stops = match (left, all) {
            (0, _) => {
                effects.push(format!("{name} has nothing left to run on {date}."));
                continue;
            }
            (1, 1) => format!("{name} will not run on {date}."),
            (left, all) if left == all => format!("{name} will not run on {date}, {left} times."),
            (1, _) => format!("{name} will not run 1 more time on {date}."),
            (left, _) => format!("{name} will not run {left} more times on {date}."),
        };
        let after = match ops.registry.follow_ons(schedule.task).len() {
            0 => String::new(),
            1 => " 1 task starts after it.".to_owned(),
            count => format!(" {count} tasks start after it."),
        };
        effects.push(stops + &after);
    }
    Ok(effects)
}

/// Turns one date of some schedules off. Applied, it answers the new overrides' ids.
pub(crate) async fn add_override(
    ops: &Operations,
    by: &Permit,
    mode: Mode,
    request: OverrideRequest,
) -> Result<Acted, Error> {
    by.require_any(Action::AddOverride)?;
    let mut permission = None;
    for sched_name in &request.schedules {
        if let Some(schedule) = ops.registry.schedules.get(sched_name) {
            permission = Some(by.allowed_on_task(&ops.registry, Action::AddOverride, schedule.task)?);
        } else if !by.can_view() && !by.may_everywhere(Action::AddOverride) {
            return Err(by.missing_target(Action::AddOverride, || no_schedule(sched_name)));
        }
    }
    if request.note.trim().is_empty() {
        return Err(Error::BadRequest("an override needs a note saying why".to_owned()));
    }
    let effects = effects(ops, request.date, &request.schedules).await?;
    if mode == Mode::Preview {
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let permission = permission.expect("every schedule authorized");
    let names: Vec<&str> = request.schedules.iter().map(String::as_str).collect::<BTreeSet<_>>().into_iter().collect();
    let actor = permission.audit_name();
    let mut transaction = ops.pool.begin().await?;
    let ids = overrides::save_many(&mut transaction, &names, request.date, &request.note, actor).await?;
    // Saving overrides marks the schedules due, so their next times are worked out again.
    schedules::due_now_many(&mut transaction, &names).await?;
    audit::record_many_schedules(
        &mut transaction,
        &permission,
        &names,
        json!({ "date": request.date, "note": request.note }),
    )
    .await?;
    transaction.commit().await?;
    Ok(Acted::Done(Done { message: effects.join(" "), ids, ..Done::default() }))
}

/// The overrides of these schedules on `date`, however old, for a page that names each schedule once.
#[cfg(feature = "console")]
pub(crate) async fn on_date(ops: &Operations, date: Date, schedules: &[&str]) -> Result<Vec<OverrideView>, Error> {
    let rows = overrides::rows_in_range(&ops.pool, schedules, date, date).await?;
    Ok(rows.into_iter().map(override_view).collect())
}

/// One override, by id.
#[cfg(feature = "console")]
pub(crate) async fn an_override(ops: &Operations, id: i64) -> Result<OverrideView, Error> {
    Ok(override_view(stored(ops, id).await?))
}

#[cfg(feature = "console")]
async fn stored(ops: &Operations, id: i64) -> Result<OverrideRow, Error> {
    overrides::get(&ops.pool, id).await?.ok_or_else(|| gone(id))
}

fn gone(id: i64) -> Error {
    Error::NotFound(format!("there is no override {id}"))
}

/// Removes an override, restoring the schedule's usual times on its date. An override of a
/// schedule this build no longer has is removed too, so one left by a removed schedule can be
/// cleared.
pub(crate) async fn remove_override(ops: &Operations, by: &Permit, id: i64) -> Result<Done, Error> {
    by.require_any(Action::RemoveOverride)?;
    let row =
        overrides::get(&ops.pool, id).await?.ok_or_else(|| by.missing_target(Action::RemoveOverride, || gone(id)))?;
    let permission = by.allowed_on_schedule(&ops.registry, Action::RemoveOverride, &row.schedule)?;
    let known = ops.registry.schedules.contains_key(&row.schedule);
    let mut transaction = ops.pool.begin().await?;
    // Another removal may have taken it since it was read; only the one that removes it is audited.
    if !overrides::remove(&mut transaction, id).await? {
        return Err(gone(id));
    }
    if known {
        schedules::due_now(&mut transaction, &row.schedule).await?;
    }
    audit::record(&mut transaction, &permission, None, None, Some(&row.schedule), json!({ "date": row.date })).await?;
    transaction.commit().await?;
    Ok(done("The override is removed.", None, Some(id)))
}
