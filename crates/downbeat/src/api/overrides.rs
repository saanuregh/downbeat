//! Dated overrides of schedules: `/v1/overrides`.

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use axum::response::IntoResponse;
use chrono::NaiveDate;
use downbeat_api::Scope;
use downbeat_api::types::{AuditAction, Done, OverrideRequest, OverrideView, Page};
use downbeat_api::with_defaults;
use serde::Deserialize;
use serde_json::json;

use super::{Acted, PreviewQuery, done, known_schedule, page_of, page_size, preview};
use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::schedule::{DayPlan, plan};
use crate::store::overrides::{self, OverrideRow};
use crate::store::{audit, schedules};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OverridesQuery {
    /// Only the overrides of this date.
    date: Option<NaiveDate>,
    limit: Option<i64>,
    cursor: Option<String>,
}

/// `GET /overrides`: from 30 days ago on, by date and then schedule, which is unique. The unique
/// index on (schedule, date) finds each visible schedule's rows; overrides are made by people, so
/// sorting the few found is cheap.
pub(crate) async fn overrides(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<OverridesQuery>,
) -> Answer<Page<OverrideView>> {
    caller.require(Scope::Read)?;
    let visible: Vec<&str> = state.registry.schedules.values().map(|schedule| schedule.name.as_str()).collect();
    let size = page_size(query.limit);
    let after = query.cursor.as_deref().map(override_cursor).transpose()?;
    let rows = overrides::page(&state.pool, &visible, query.date, after.as_ref(), size + 1).await?;
    let items = rows.into_iter().map(override_view).collect();
    Ok(Json(page_of(items, size, |view: &OverrideView| format!("{}/{}", view.date, view.schedule))))
}

/// The date and schedule an overrides cursor holds, written `2030-01-07/report`.
fn override_cursor(text: &str) -> Result<(NaiveDate, String), ApiFailure> {
    let bad = || ApiFailure::bad_request("the cursor is not one this API returned");
    let (date, schedule) = text.split_once('/').ok_or_else(bad)?;
    Ok((date.parse().map_err(|_| bad())?, schedule.to_owned()))
}

fn override_view(row: OverrideRow) -> OverrideView {
    with_defaults!(OverrideView {
        override_id: row.override_id,
        schedule: row.schedule,
        date: row.date,
        change: row.change,
        note: row.note,
        created_by: row.created_by,
    })
}

/// `POST /overrides`: turn one date of some schedules off.
pub(crate) async fn add_override(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<PreviewQuery>,
    Json(request): Json<OverrideRequest>,
) -> Acted {
    caller.require(Scope::Administer)?;
    if request.note.trim().is_empty() {
        return Err(ApiFailure::bad_request("an override needs a note saying why"));
    }
    if request.schedules.is_empty() {
        return Err(ApiFailure::bad_request("name at least one schedule"));
    }
    let mut effects = Vec::new();
    for name in &request.schedules {
        known_schedule(&state, name)?;
        let schedule = &state.registry.schedules[name];
        let overrides = overrides::of_schedule(&state.pool, name).await?;
        let (before, _) = plan::plan_for(&state.registry, schedule, &overrides, request.date)
            .await
            .map_err(ApiFailure::rule_failed)?;
        let before = schedule.occurrences_on(request.date, &before);
        let after = schedule.occurrences_on(request.date, &DayPlan::Off(request.note.clone()));
        effects.push(format!("{name} on {}: {} occurrence(s) instead of {}.", request.date, after.len(), before.len()));
    }
    if query.preview {
        return preview(effects, Vec::new());
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    let mut ids = Vec::new();
    for name in &request.schedules {
        let id = overrides::save(&mut transaction, name, request.date, request.change, &request.note, &by).await?;
        ids.push(id);
        // Saving an override marks the schedule due, so its next time is worked out again.
        schedules::due_now(&mut transaction, name).await?;
        audit::record(
            &mut transaction,
            &by,
            AuditAction::AddOverride,
            None,
            None,
            Some(name),
            json!({ "date": request.date, "change": request.change, "note": request.note }),
        )
        .await?;
    }
    transaction.commit().await?;
    let answer = with_defaults!(Done { message: effects.join(" "), ids });
    Ok(Json(answer).into_response())
}

/// `DELETE /overrides/{id}`.
pub(crate) async fn remove_override(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    caller.require(Scope::Administer)?;
    let row = overrides::get(&state.pool, id)
        .await?
        .ok_or_else(|| ApiFailure::not_found(format!("there is no override {id}")))?;
    known_schedule(&state, &row.schedule)?;
    if query.preview {
        return preview(vec![format!("Would restore {}'s usual times on {}.", row.schedule, row.date)], Vec::new());
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    overrides::remove(&mut transaction, id).await?;
    schedules::due_now(&mut transaction, &row.schedule).await?;
    audit::record(
        &mut transaction,
        &by,
        AuditAction::RemoveOverride,
        None,
        None,
        Some(&row.schedule),
        json!({ "date": row.date }),
    )
    .await?;
    transaction.commit().await?;
    done("The override is removed.", None, Some(id))
}
