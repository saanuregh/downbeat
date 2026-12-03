//! Pausing and resuming schedules, jobs, queues and everything: one resource, `/v1/pauses`.

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use chrono::{DateTime, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{ActivePause, Page, PauseKind, PauseRequest};
use downbeat_api::with_defaults;
use serde::Deserialize;
use serde_json::json;

use super::{Acted, PreviewQuery, done, job, known_schedule, page_of, page_size, preview};
use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::reasons;
use crate::schedule::plan;
use crate::store::{audit, overrides, pauses};

async fn pause(
    state: &State,
    caller: &Caller,
    kind: PauseKind,
    name: &str,
    preview_only: bool,
    request: PauseRequest,
) -> Acted {
    known_target(state, kind, name)?;
    caller.require(Scope::Administer)?;
    if request.note.trim().is_empty() {
        return Err(ApiFailure::bad_request("a pause needs a note saying why"));
    }
    if request.until.is_none() && !request.until_resumed {
        return Err(ApiFailure::bad_request(
            "give the pause an end time with `until`, or set `until_resumed`: a forgotten pause is a silent outage",
        ));
    }
    if let Some(until) = request.until
        && !crate::store::in_future(&state.pool, until).await?
    {
        return Err(ApiFailure::bad_request("the pause would end in the past"));
    }
    let until_text = reasons::pause_until(request.until);
    if preview_only {
        let effect = match kind {
            PauseKind::Schedule => {
                let removed = match occurrences_until(state, name, request.until).await? {
                    count if count > PREVIEW_COUNT_CAP => "more than 10,000 occurrences".to_owned(),
                    count => format!("{count} occurrence(s)"),
                };
                format!(
                    "Would stop schedule {name} creating runs {until_text}; {removed} would not run. The job can still be started by hand."
                )
            }
            PauseKind::Job => {
                format!("Would hold every run of {name}, however it was started, {until_text}. Running ones continue.")
            }
            PauseKind::All => format!(
                "Would hold every run of every job {until_text}. Running ones continue; schedules still create runs, which wait."
            ),
            _ => format!("Would hold every run on queue {name} {until_text}. Running ones continue."),
        };
        return preview(vec![effect], Vec::new());
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    pauses::pause(&mut transaction, kind, name, request.until, &by, &request.note).await?;
    let (job, schedule) = match kind {
        PauseKind::Job => (Some(name), None),
        PauseKind::Schedule => (None, Some(name)),
        _ => (None, None),
    };
    audit::record(
        &mut transaction,
        &by,
        &format!("pause_{}", kind.as_str()),
        job,
        None,
        schedule,
        json!({ "note": request.note, "until": request.until }),
    )
    .await?;
    transaction.commit().await?;
    done(format!("Paused {until_text}."), None, None)
}

/// A pause's preview counts the occurrences it stops up to this many, so a long pause of a frequent
/// schedule costs the scheduler no more than a short one.
const PREVIEW_COUNT_CAP: usize = 10_000;

/// How many occurrences of a schedule fall between now and a pause's end (a day ahead if none);
/// any count over [`PREVIEW_COUNT_CAP`] means more than it.
async fn occurrences_until(state: &State, name: &str, until: Option<DateTime<Utc>>) -> Result<usize, ApiFailure> {
    let schedule = state
        .registry
        .schedules
        .get(name)
        .ok_or_else(|| ApiFailure::not_found(format!("there is no schedule named {name}")))?;
    let overrides = overrides::of_schedule(&state.pool, name).await?;
    let until = until.unwrap_or_else(|| Utc::now() + chrono::TimeDelta::days(1));
    plan::count_between(&state.registry, schedule, &overrides, (Utc::now(), until), PREVIEW_COUNT_CAP)
        .await
        .map_err(ApiFailure::rule_failed)
}

async fn resume(state: &State, caller: &Caller, kind: PauseKind, name: &str, preview_only: bool) -> Acted {
    known_target(state, kind, name)?;
    caller.require(Scope::Administer)?;
    let kind_word = kind.as_str();
    if preview_only {
        if !pauses::is_active(&state.pool, kind, name).await? {
            return Err(not_paused(kind_word, name));
        }
        return preview(
            vec![format!(
                "Would resume {kind_word} {name}; runs it held are claimed as usual, and scheduled runs whose occurrence has expired end as expired."
            )],
            Vec::new(),
        );
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    if !pauses::resume(&mut transaction, kind, name).await? {
        return Err(not_paused(kind_word, name));
    }
    audit::record(
        &mut transaction,
        &by,
        &format!("resume_{kind_word}"),
        (kind == PauseKind::Job).then_some(name),
        None,
        (kind == PauseKind::Schedule).then_some(name),
        json!({}),
    )
    .await?;
    transaction.commit().await?;
    done("Resumed.", None, None)
}

fn not_paused(kind_word: &str, name: &str) -> ApiFailure {
    ApiFailure::conflict(format!("{kind_word} {name} is not paused"))
}

/// `PUT /pauses/{kind}/{name}`.
pub(crate) async fn put_pause(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path((kind, name)): Path<(PauseKind, String)>,
    Query(query): Query<PreviewQuery>,
    Json(request): Json<PauseRequest>,
) -> Acted {
    named_kind(kind)?;
    pause(&state, &caller, kind, &name, query.preview, request).await
}

/// `DELETE /pauses/{kind}/{name}`.
pub(crate) async fn delete_pause(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path((kind, name)): Path<(PauseKind, String)>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    named_kind(kind)?;
    resume(&state, &caller, kind, &name, query.preview).await
}

/// `PUT /pauses/all`: hold every run of every job, for an outage or maintenance.
pub(crate) async fn put_pause_of_all(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<PreviewQuery>,
    Json(request): Json<PauseRequest>,
) -> Acted {
    pause(&state, &caller, PauseKind::All, "all", query.preview, request).await
}

/// `DELETE /pauses/all`: end the pause of everything.
pub(crate) async fn delete_pause_of_all(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    resume(&state, &caller, PauseKind::All, "all", query.preview).await
}

/// The pause of everything has a path of its own, so `/pauses/all/{name}` names nothing.
fn named_kind(kind: PauseKind) -> Result<(), ApiFailure> {
    if kind == PauseKind::All {
        return Err(ApiFailure::not_found("the pause of everything is at /v1/pauses/all"));
    }
    Ok(())
}

/// Refuses a target this build does not have.
fn known_target(state: &State, kind: PauseKind, name: &str) -> Result<(), ApiFailure> {
    match kind {
        PauseKind::Schedule => known_schedule(state, name).map(|_| ()),
        PauseKind::Job => job(state, name).map(|_| ()),
        PauseKind::Queue => {
            let known = state.registry.jobs.values().any(|job| job.spec.policy.queue == name);
            if known { Ok(()) } else { Err(ApiFailure::not_found(format!("no job in this build uses queue {name}"))) }
        }
        PauseKind::All => Ok(()),
        _ => Err(ApiFailure::not_found(format!("there is nothing to pause of kind {}", kind.as_str()))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PausesQuery {
    limit: Option<i64>,
    cursor: Option<String>,
}

/// `GET /pauses`: the active pauses, by kind and then name, which the primary key orders, so the
/// pause of everything comes first.
pub(crate) async fn pauses(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<PausesQuery>,
) -> Answer<Page<ActivePause>> {
    caller.require(Scope::Read)?;
    let size = page_size(query.limit);
    let after = query
        .cursor
        .as_deref()
        .map(|text| {
            text.split_once('/').ok_or_else(|| ApiFailure::bad_request("the cursor is not one this API returned"))
        })
        .transpose()?;
    let rows = pauses::active_page(&state.pool, after, size + 1).await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let (kind, name) = (row.kind, row.name.clone());
            with_defaults!(ActivePause { kind, name, pause: row.into_view() })
        })
        .collect();
    Ok(Json(page_of(items, size, |item: &ActivePause| format!("{}/{}", item.kind.as_str(), item.name))))
}
