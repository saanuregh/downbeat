//! Dated overrides of schedules, and backfills.

use super::pauses::known_schedule;
use super::{Acted, PreviewQuery, done, job, preview};

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use axum::response::IntoResponse;
use downbeat_api::Scope;
use downbeat_api::types::{BackfillRequest, Done, OverrideRequest};
use downbeat_api::with_defaults;
use serde_json::json;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::Failure;
use crate::schedule::DayPlan;
use crate::scheduler::plan;
use crate::store::audit;
use crate::store::cancel::{self};
use crate::store::ending::lock_chain;

/// `POST /overrides`: turn one date of some schedules off.
pub(crate) async fn add_override(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<PreviewQuery>,
    Json(request): Json<OverrideRequest>,
) -> Acted {
    caller.require(Scope::Administer)?;
    if request.note.trim().is_empty() {
        return Err(Failure::bad_request("an override needs a note saying why"));
    }
    if request.schedules.is_empty() {
        return Err(Failure::bad_request("name at least one schedule"));
    }
    let mut effects = Vec::new();
    for name in &request.schedules {
        known_schedule(&state, name)?;
        let schedule = &state.registry.schedules[name];
        let overrides = plan::overrides_for(&state.pool, name).await?;
        let (before, _) =
            plan::plan_for(&state.registry, schedule, &overrides, request.date).await.map_err(Failure::bad_request)?;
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
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO downbeat.schedule_override (schedule, on_date, change, note, created_by) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (schedule, on_date) DO UPDATE SET change = EXCLUDED.change, note = EXCLUDED.note,
                    created_by = EXCLUDED.created_by, created_at = now()
             RETURNING override_id",
        )
        .bind(name)
        .bind(request.date)
        .bind(request.change.as_str())
        .bind(&request.note)
        .bind(&by)
        .fetch_one(&mut *transaction)
        .await?;
        ids.push(id);
        // Saving an override marks the schedule due, so its next time is worked out again.
        sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = $1")
            .bind(name)
            .execute(&mut *transaction)
            .await?;
        audit::record(
            &mut transaction,
            &by,
            "add_override",
            None,
            None,
            Some(name),
            json!({ "date": request.date, "change": request.change, "note": request.note }),
        )
        .await?;
    }
    transaction.commit().await?;
    let answer = with_defaults!(Done { message: effects.join(" "), id: ids.last().copied(), ids });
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
    let row: plan::OverrideRow = sqlx::query_as("SELECT * FROM downbeat.schedule_override WHERE override_id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| Failure::not_found(format!("there is no override {id}")))?;
    known_schedule(&state, &row.schedule)?;
    if query.preview {
        return preview(vec![format!("Would restore {}'s usual times on {}.", row.schedule, row.on_date)], Vec::new());
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    sqlx::query("DELETE FROM downbeat.schedule_override WHERE override_id = $1")
        .bind(id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = $1")
        .bind(&row.schedule)
        .execute(&mut *transaction)
        .await?;
    audit::record(
        &mut transaction,
        &by,
        "remove_override",
        None,
        None,
        Some(&row.schedule),
        json!({ "date": row.on_date }),
    )
    .await?;
    transaction.commit().await?;
    done("The override is removed.", None, Some(id))
}

/// `POST /backfills`: a dated job, a date range.
pub(crate) async fn start_backfill(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<PreviewQuery>,
    Json(request): Json<BackfillRequest>,
) -> Acted {
    caller.require(Scope::Administer)?;
    let found = job(&state, &request.job)?;
    let name = &request.job;
    if !found.spec.dated {
        return Err(Failure::bad_request(format!(
            "{name} is not dated: give its function a `date: ForDate` parameter"
        )));
    }
    if found.spec.latest_date_only {
        return Err(Failure::bad_request(format!("{name} runs for its latest date only, so it cannot be backfilled")));
    }
    if let Some(schedule) = &request.schedule
        && !found.schedules.contains(schedule)
    {
        return Err(Failure::bad_request(format!("{schedule} is not one of {name}'s schedules")));
    }
    let input = match &request.input {
        Some(input) => Some(
            found
                .spec
                .input_ops
                .keyed(name, input.clone(), true)
                .map_err(|error| {
                    Failure::unprocessable(format!("the input does not match {name}'s input type: {error}"))
                })?
                .input,
        ),
        None if found.spec.takes_input && request.schedule.is_none() => {
            return Err(Failure::bad_request(format!(
                "{name} takes an input: give `input`, or a `schedule` to take it from"
            )));
        }
        None => None,
    };
    if request.from > request.to {
        return Err(Failure::bad_request("the range ends before it begins"));
    }
    if query.preview {
        return preview(
            vec![format!(
                "Would run {name} for each of its dates from {} to {}, one date at a time.",
                request.from, request.to
            )],
            Vec::new(),
        );
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (job_name, schedule, input, from_date, to_date, next_date, continue_on_failure, created_by)
         VALUES ($1, $2, $3, $4, $5, $4, $6, $7) RETURNING backfill_id",
    )
    .bind(name)
    .bind(&request.schedule)
    .bind(&input)
    .bind(request.from)
    .bind(request.to)
    .bind(request.continue_on_failure)
    .bind(&by)
    .fetch_one(&mut *transaction)
    .await?;
    audit::record(
        &mut transaction,
        &by,
        "start_backfill",
        Some(name),
        None,
        request.schedule.as_deref(),
        json!({ "from": request.from, "to": request.to }),
    )
    .await?;
    transaction.commit().await?;
    done(format!("Backfilling {name} from {} to {}.", request.from, request.to), None, Some(id))
}

/// `POST /backfills/{id}/cancel`.
pub(crate) async fn cancel_backfill(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    caller.require(Scope::Administer)?;
    let job: String = sqlx::query_scalar("SELECT job_name FROM downbeat.backfill WHERE backfill_id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| Failure::not_found(format!("there is no backfill {id}")))?;
    if query.preview {
        return preview(vec!["Would stop the backfill and cancel the date it is running now.".to_owned()], Vec::new());
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    let chain: Option<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE downbeat.backfill SET state = 'cancelled', reason = $2 WHERE backfill_id = $1 AND state = 'running' RETURNING current_chain",
    )
    .bind(id)
    .bind(format!("Cancelled by {by}."))
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(chain) = chain else { return Err(Failure::conflict("the backfill is not running")) };
    if let Some(chain) = chain {
        lock_chain(&mut transaction, chain).await?;
        cancel::cancel_chain(
            &mut transaction,
            &state.registry,
            chain,
            &format!("Cancelled with its backfill by {by}."),
            &by,
        )
        .await?;
    }
    audit::record(&mut transaction, &by, "cancel_backfill", Some(&job), None, None, json!({ "backfill_id": id }))
        .await?;
    transaction.commit().await?;
    done("The backfill is cancelled.", None, Some(id))
}
