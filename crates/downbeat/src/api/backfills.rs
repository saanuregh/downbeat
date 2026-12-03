//! Backfills: a dated job run for each of its dates in a range. `/v1/backfills`.

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use downbeat_api::Scope;
use downbeat_api::types::{AuditAction, BackfillRequest, BackfillView, Page};
use downbeat_api::with_defaults;
use serde::Deserialize;
use serde_json::json;

use super::{Acted, PreviewQuery, done, id_cursor, job, page_of, page_size, preview};
use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::reasons;
use crate::store::backfills::{self, BackfillRow, NewBackfill};
use crate::store::ending::lock_chain;
use crate::store::{audit, cancel};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackfillsQuery {
    /// Only this job's backfills.
    job: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

/// `GET /backfills`: newest first, by id. The primary key serves the order and the cursor; the job
/// filter is checked on the way, and backfills are made by people, so there are few to pass over.
pub(crate) async fn backfills(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<BackfillsQuery>,
) -> Answer<Page<BackfillView>> {
    caller.require(Scope::Read)?;
    let size = page_size(query.limit);
    let before = query.cursor.as_deref().map(id_cursor).transpose()?;
    let rows = backfills::page(&state.pool, query.job.as_deref(), before, size + 1).await?;
    let items = rows.into_iter().map(backfill_view).collect();
    Ok(Json(page_of(items, size, |backfill| backfill.backfill_id.to_string())))
}

fn backfill_view(row: BackfillRow) -> BackfillView {
    with_defaults!(BackfillView {
        backfill_id: row.backfill_id,
        job: row.job_name,
        schedule: row.schedule,
        input: row.input,
        from: row.from_date,
        to: row.to_date,
        // `reached` is the day after the latest date started, so that date is the one before;
        // before any has started, it is the first date.
        reached: if row.reached > row.from_date {
            row.reached.pred_opt().unwrap_or(row.reached)
        } else {
            row.from_date
        },
        state: row.state,
        reason: row.reason,
        continue_on_failure: row.continue_on_failure,
        created_by: row.created_by,
        created_at: row.created_at,
    })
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
        return Err(ApiFailure::bad_request(format!(
            "{name} is not dated: give its function a `date: ForDate` parameter"
        )));
    }
    if found.spec.latest_date_only {
        return Err(ApiFailure::bad_request(format!(
            "{name} runs for its latest date only, so it cannot be backfilled"
        )));
    }
    if let Some(schedule) = &request.schedule
        && !found.schedules.contains(schedule)
    {
        return Err(ApiFailure::bad_request(format!("{schedule} is not one of {name}'s schedules")));
    }
    let input = match &request.input {
        Some(input) => Some(
            found
                .spec
                .input_ops
                .keyed(name, input.clone(), true)
                .map_err(|error| {
                    ApiFailure::unprocessable(format!("the input does not match {name}'s input type: {error}"))
                })?
                .input,
        ),
        None if found.spec.takes_input && request.schedule.is_none() => {
            return Err(ApiFailure::bad_request(format!(
                "{name} takes an input: give `input`, or a `schedule` to take it from"
            )));
        }
        None => None,
    };
    if request.from > request.to {
        return Err(ApiFailure::bad_request("the range ends before it begins"));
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
    let backfill = NewBackfill {
        job: name,
        schedule: request.schedule.as_deref(),
        input: input.as_ref(),
        from: request.from,
        to: request.to,
        continue_on_failure: request.continue_on_failure,
        by: &by,
    };
    let id = backfills::create(&mut transaction, &backfill).await?;
    audit::record(
        &mut transaction,
        &by,
        AuditAction::StartBackfill,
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
    let job = backfills::job_of(&state.pool, id)
        .await?
        .ok_or_else(|| ApiFailure::not_found(format!("there is no backfill {id}")))?;
    if query.preview {
        return preview(vec!["Would stop the backfill and cancel the date it is running now.".to_owned()], Vec::new());
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    let chain = backfills::cancel(&mut transaction, id, &reasons::cancelled(&by)).await?;
    let Some(chain) = chain else { return Err(ApiFailure::conflict("the backfill is not running")) };
    // A chain that pruning removed has nothing left to cancel.
    if let Some(chain) = chain
        && lock_chain(&mut transaction, chain).await?.is_some()
    {
        cancel::cancel_chain(&mut transaction, &state.registry, chain, &reasons::cancelled_with_backfill(&by), &by)
            .await?;
    }
    audit::record(
        &mut transaction,
        &by,
        AuditAction::CancelBackfill,
        Some(&job),
        None,
        None,
        json!({ "backfill_id": id }),
    )
    .await?;
    transaction.commit().await?;
    done("The backfill is cancelled.", None, Some(id))
}
