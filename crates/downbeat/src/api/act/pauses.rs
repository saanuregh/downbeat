//! Pausing and resuming schedules, jobs, queues and everything: one resource, `/v1/pauses`.

use super::{Acted, PreviewQuery, done, job, preview};

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use chrono::{DateTime, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{PauseKind, PauseRequest};
use serde_json::json;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::Failure;
use crate::schedule::CompiledSchedule;
use crate::scheduler::plan;
use crate::store::audit;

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
        return Err(Failure::bad_request("a pause needs a note saying why"));
    }
    if request.until.is_none() && !request.until_resumed {
        return Err(Failure::bad_request(
            "give the pause an end time with `until`, or set `until_resumed`: a forgotten pause is a silent outage",
        ));
    }
    if let Some(until) = request.until {
        let in_future: bool = sqlx::query_scalar("SELECT $1 > now()").bind(until).fetch_one(&state.pool).await?;
        if !in_future {
            return Err(Failure::bad_request("the pause would end in the past"));
        }
    }
    let until_text = request
        .until
        .map_or_else(|| "until resumed".to_owned(), |until| format!("until {}", until.format("%Y-%m-%d %H:%M UTC")));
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
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, until, paused_by, note) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (kind, name) DO UPDATE SET until = EXCLUDED.until, paused_by = EXCLUDED.paused_by, note = EXCLUDED.note, created_at = now()",
    )
    .bind(kind.as_str())
    .bind(name)
    .bind(request.until)
    .bind(&by)
    .bind(&request.note)
    .execute(&mut *transaction)
    .await?;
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
async fn occurrences_until(state: &State, name: &str, until: Option<DateTime<Utc>>) -> Result<usize, Failure> {
    let schedule = state
        .registry
        .schedules
        .get(name)
        .ok_or_else(|| Failure::not_found(format!("there is no schedule named {name}")))?;
    let overrides = plan::overrides_for(&state.pool, name).await?;
    let until = until.unwrap_or_else(|| Utc::now() + chrono::TimeDelta::days(1));
    plan::count_between(&state.registry, schedule, &overrides, (Utc::now(), until), PREVIEW_COUNT_CAP)
        .await
        .map_err(Failure::rule_failed)
}

async fn resume(state: &State, caller: &Caller, kind: PauseKind, name: &str, preview_only: bool) -> Acted {
    known_target(state, kind, name)?;
    caller.require(Scope::Administer)?;
    let kind_word = kind.as_str();
    if preview_only {
        let paused: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM downbeat.pause WHERE kind = $1 AND name = $2 AND (until IS NULL OR until > now()))",
        )
        .bind(kind_word)
        .bind(name)
        .fetch_one(&state.pool)
        .await?;
        if !paused {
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
    // A pause whose end time has passed no longer holds anything, so it cannot be resumed.
    let removed =
        sqlx::query("DELETE FROM downbeat.pause WHERE kind = $1 AND name = $2 AND (until IS NULL OR until > now())")
            .bind(kind_word)
            .bind(name)
            .execute(&mut *transaction)
            .await?;
    if removed.rows_affected() == 0 {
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

fn not_paused(kind_word: &str, name: &str) -> Failure {
    Failure::conflict(format!("{kind_word} {name} is not paused"))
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
fn named_kind(kind: PauseKind) -> Result<(), Failure> {
    if kind == PauseKind::All {
        return Err(Failure::not_found("the pause of everything is at /v1/pauses/all"));
    }
    Ok(())
}

/// Refuses a target this build does not have.
fn known_target(state: &State, kind: PauseKind, name: &str) -> Result<(), Failure> {
    match kind {
        PauseKind::Schedule => known_schedule(state, name).map(|_| ()),
        PauseKind::Job => job(state, name).map(|_| ()),
        PauseKind::Queue => {
            let known = state.registry.jobs.values().any(|job| job.spec.policy.queue == name);
            if known { Ok(()) } else { Err(Failure::not_found(format!("no job in this build uses queue {name}"))) }
        }
        PauseKind::All => Ok(()),
        _ => Err(Failure::not_found(format!("there is nothing to pause of kind {}", kind.as_str()))),
    }
}

pub(super) fn known_schedule<'a>(state: &'a State, name: &str) -> Result<&'a CompiledSchedule, Failure> {
    state.registry.schedules.get(name).ok_or_else(|| Failure::not_found(format!("there is no schedule named {name}")))
}
