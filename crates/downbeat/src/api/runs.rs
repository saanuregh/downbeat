//! Runs: the one list of runs and a single run (`GET /runs`, `GET /runs/{id}`), and acting on a
//! run: cancel, retry this step, mark as succeeded, check now.

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use chrono::{DateTime, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{AuditAction, MarkSucceededRequest, Page, RunStatus, RunView, RunsQuery, StartedBy};
use downbeat_api::with_defaults;
use serde_json::json;
use uuid::Uuid;

use super::{Acted, Found, PreviewQuery, done, find_run, job, page_size, preview, started_by};
use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::reasons;
use crate::store::cancel::{self, Cancelled};
use crate::store::ending::{self, lock_chain};
use crate::store::run_lists::{self, RunFilters};
use crate::store::runs::{self, NewRun, Place, RunRow};
use crate::store::{audit, chains, history};
use crate::views;

/// Where a page of runs continues: in the unfinished runs, or in the history.
enum Cursor {
    Unfinished(DateTime<Utc>, Uuid),
    Finished(DateTime<Utc>, Uuid),
}

impl Cursor {
    fn parse(text: &str) -> Result<Cursor, ApiFailure> {
        let bad = || ApiFailure::bad_request("the cursor is not one this API returned");
        let mut parts = text.splitn(3, '_');
        let (Some(kind), Some(micros), Some(id)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad());
        };
        let at = DateTime::from_timestamp_micros(micros.parse().map_err(|_| bad())?).ok_or_else(bad)?;
        let id = id.parse().map_err(|_| bad())?;
        match kind {
            "u" => Ok(Cursor::Unfinished(at, id)),
            "f" => Ok(Cursor::Finished(at, id)),
            _ => Err(bad()),
        }
    }

    fn text(&self) -> String {
        match self {
            Cursor::Unfinished(at, id) => format!("u_{}_{id}", at.timestamp_micros()),
            Cursor::Finished(at, id) => format!("f_{}_{id}", at.timestamp_micros()),
        }
    }
}

/// One list of runs: unfinished ones first, newest first, then finished ones, newest first. The
/// query's words are read strictly ([`RunsQuery`]), so a misspelt one is refused, not matched.
pub(crate) async fn runs(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<RunsQuery>,
) -> Answer<Page<RunView>> {
    caller.require(Scope::Read)?;
    let limit = page_size(query.page.limit.map(i64::from));
    let cursor = query.page.cursor.as_deref().map(Cursor::parse).transpose()?;
    if query.for_date.is_some() && query.job.is_none() {
        return Err(ApiFailure::bad_request("filter by for_date only together with job"));
    }
    let jobs = jobs_filter(&state, &query)?;
    let filters = RunFilters {
        jobs: jobs.as_ref(),
        started_by: query.started_by,
        queue: query.queue.as_ref(),
        from: query.from,
        to: query.to,
        for_date: query.for_date,
        input: query.input.as_ref(),
        status: query.status,
        skipped_because: query.skipped_because,
        failed_because: query.failed_because,
    };
    let unfinished_status = |status: RunStatus| matches!(status, RunStatus::Queued | RunStatus::Running);
    let wants_unfinished =
        query.status.is_none_or(unfinished_status) && query.skipped_because.is_none() && query.failed_because.is_none();
    let wants_finished = query.status.is_none_or(|status| !unfinished_status(status)) && query.queued_because.is_none();

    let mut items = Vec::new();
    let mut next = None;
    if wants_unfinished && !matches!(cursor, Some(Cursor::Finished(..))) {
        let before = match &cursor {
            Some(Cursor::Unfinished(at, id)) => Some((*at, *id)),
            _ => None,
        };
        let rows = run_lists::unfinished(&state.pool, &filters, before, limit + 1).await?;
        let examined = usize::try_from(limit).unwrap_or(usize::MAX);
        // The cursor marks the last row examined, kept or not, so a filtered-out page still pages on.
        if rows.len() > examined {
            let last = &rows[examined - 1];
            next = Some(Cursor::Unfinished(last.created_at, last.run_id).text());
        }
        let rows: Vec<RunRow> = rows.into_iter().take(examined).collect();
        for view in views::unfinished(&state.pool, &state.registry, rows).await? {
            if query.queued_because.is_none_or(|because| view.queued_because == Some(because)) {
                items.push(view);
            }
        }
    }
    if next.is_none() && wants_finished && (i64::try_from(items.len()).unwrap_or(i64::MAX)) < limit {
        let room = limit - i64::try_from(items.len()).unwrap_or(i64::MAX);
        let before = match &cursor {
            Some(Cursor::Finished(at, id)) => Some((*at, *id)),
            _ => None,
        };
        let rows = run_lists::finished(&state.pool, &filters, before, room + 1).await?;
        let more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > room;
        for row in rows.into_iter().take(usize::try_from(room).unwrap_or(0)) {
            items.push(views::finished(&state.registry, row, None));
        }
        if more && let Some(last) = items.last() {
            next = last.finished_at.map(|at| Cursor::Finished(at, last.run_id).text());
        }
    }
    Ok(Json(with_defaults!(Page { items, next_cursor: next })))
}

/// The jobs a list shows: every job, narrowed by `job` and `pipeline`.
fn jobs_filter(state: &State, query: &RunsQuery) -> Result<Option<Vec<String>>, ApiFailure> {
    let mut jobs: Option<Vec<String>> = query.job.clone().map(|job| vec![job]);
    if let Some(pipeline) = &query.pipeline {
        let in_pipeline: Vec<String> = state
            .registry
            .pipelines
            .get(pipeline)
            .ok_or_else(|| ApiFailure::not_found(format!("there is no pipeline named {pipeline}")))?
            .iter()
            .map(|job| (*job).to_owned())
            .collect();
        jobs = Some(match jobs {
            Some(jobs) => jobs.into_iter().filter(|job| in_pipeline.contains(job)).collect(),
            None => in_pipeline,
        });
    }
    Ok(jobs)
}

pub(crate) async fn run(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> Answer<RunView> {
    caller.require(Scope::Read)?;
    let mut connection = state.pool.acquire().await?;
    if let Some(row) = runs::get(&mut connection, id).await? {
        let detail =
            views::detail(&state.pool, (id, row.chain_id), row.parents.clone(), &row.call_log, None, None).await?;
        let views = views::unfinished(&state.pool, &state.registry, vec![row]).await?;
        let mut view = views.into_iter().next().expect("one view for one row");
        view.detail = Some(detail);
        return Ok(Json(view));
    }
    let row = history::get(&mut *connection, id)
        .await?
        .ok_or_else(|| ApiFailure::not_found(format!("there is no run {id}")))?;
    let detail = views::detail(
        &state.pool,
        (id, row.chain_id),
        row.parents.clone(),
        &row.call_log,
        row.error_chain.clone(),
        row.stderr_tail.clone(),
    )
    .await?;
    Ok(Json(views::finished(&state.registry, row, Some(detail))))
}

/// `POST /runs/{id}/cancel`.
pub(crate) async fn cancel_run(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    caller.require(Scope::Operate)?;
    let Found::Unfinished(run) = find_run(&state, id).await? else {
        return Err(ApiFailure::conflict("the run has already finished"));
    };
    if query.preview {
        let effect = match run.function_started_at {
            Some(started) => {
                let checkpoint = if run.checkpoint.is_some() {
                    "it has a checkpoint, which a new start does not use"
                } else {
                    "it has no checkpoint"
                };
                let ran_for = crate::units::format_duration((Utc::now() - started).to_std().unwrap_or_default());
                format!("Would stop {} after {ran_for} of work; {checkpoint}.", run.job_name)
            }
            None => format!("Would cancel the waiting run of {}.", run.job_name),
        };
        return preview(vec![effect, "Its .after children would not run.".to_owned()], Vec::new());
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    // The run keeps its chain while it is unfinished, so a chain that is gone means the run is too.
    let cancelled = match lock_chain(&mut transaction, run.chain_id).await? {
        Some(chain) => {
            cancel::cancel_run(&mut transaction, &state.registry, run.run_id, &reasons::cancelled(&by), &by, chain)
                .await?
        }
        None => Cancelled::Gone,
    };
    audit::record(
        &mut transaction,
        &by,
        AuditAction::CancelRun,
        Some(&run.job_name),
        Some(run.run_id),
        None,
        json!({}),
    )
    .await?;
    transaction.commit().await?;
    match cancelled {
        Cancelled::Ended => done("Cancelled.", Some(run.run_id), None),
        Cancelled::Asked => {
            done("Asked the worker to stop the run; it will within a heartbeat.", Some(run.run_id), None)
        }
        Cancelled::Gone => Err(ApiFailure::conflict("the run finished before it could be cancelled")),
    }
}

/// `POST /runs/{id}/retry`: the same job and input, in the same chain, which then continues.
pub(crate) async fn retry(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    caller.require(Scope::Operate)?;
    let Found::Finished(row) = find_run(&state, id).await? else {
        return Err(ApiFailure::conflict("the run has not finished; cancel it first or wait"));
    };
    let found = job(&state, &row.job_name)?;
    if query.preview {
        if chains::cancelled(&state.pool, row.chain_id).await? {
            return Err(chain_cancelled_failure());
        }
        // The new run is undated or for the same date, and obeys the job's date rules as any start.
        let now = chrono::Utc::now();
        let date = state.registry.date_of_run(row.for_date, now, None);
        let mut effects =
            super::start::date_effects(&state.registry, found, row.input.as_ref(), date, false, now).await?;
        effects.insert(
            0,
            format!(
                "Would run {} again with the same input in the same chain; children that have not run yet would then start.",
                row.job_name
            ),
        );
        return preview(effects, Vec::new());
    }
    let by = caller.audit_name();
    let policy = &found.spec.policy;
    // A linked run that ended before it was prepared has no input of its own; as a link run
    // again, it builds its input from what its parents handed over.
    let run_started_by =
        if row.input.is_none() && row.started_by == StartedBy::Link { StartedBy::Link } else { started_by(&caller) };
    let run = NewRun {
        turn_key: row.turn_key.clone(),
        input: row.input.clone(),
        input_hash: row.input_hash.clone(),
        for_date: row.for_date,
        dry_run: row.dry_run,
        actor: Some(by.clone()),
        ..NewRun::new(
            &row.job_name,
            policy,
            run_started_by,
            Place::Chain { chain_id: row.chain_id, parents: row.parents.clone() },
        )
    };
    let mut transaction = state.pool.begin().await?;
    let chain = lock_chain(&mut transaction, row.chain_id).await?;
    let chain = chain.ok_or_else(|| ApiFailure::not_found(format!("there is no run {id}")))?;
    if chain.cancelled {
        return Err(chain_cancelled_failure());
    }
    let created = runs::create(&mut transaction, &run).await?;
    audit::record(
        &mut transaction,
        &by,
        AuditAction::Retry,
        Some(&row.job_name),
        Some(created.run_id()),
        None,
        json!({ "retried": row.run_id }),
    )
    .await?;
    transaction.commit().await?;
    done("Retrying this step in the same chain.", Some(created.run_id()), None)
}

/// `POST /runs/{id}/mark-succeeded`: after fixing data by hand, record a failed run as succeeded.
pub(crate) async fn mark_succeeded(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
    Query(query): Query<PreviewQuery>,
    Json(request): Json<MarkSucceededRequest>,
) -> Acted {
    caller.require(Scope::Administer)?;
    if request.note.trim().is_empty() {
        return Err(ApiFailure::bad_request("marking a run as succeeded needs a note saying why"));
    }
    let Found::Finished(row) = find_run(&state, id).await? else {
        return Err(ApiFailure::conflict("only a failed run can be marked as succeeded"));
    };
    if row.status != RunStatus::Failed {
        return Err(ApiFailure::conflict(format!(
            "the run {}; only a failed run can be marked as succeeded",
            row.status
        )));
    }
    let found = job(&state, &row.job_name)?;
    let what = format!("the output type of {}", row.job_name);
    let output =
        crate::guard::guarded(&what, || (found.spec.normalize_output)(request.output, true)).map_err(|error| {
            ApiFailure::unprocessable(format!("the output does not match {}'s output type: {error}", row.job_name))
        })?;
    if query.preview {
        let children = state.registry.children.get(row.job_name.as_str()).cloned().unwrap_or_default();
        return preview(
            vec![format!(
                "Would record run {} as succeeded, marked by you, and start what follows it: {}.",
                reasons::short(id),
                children.join(", ")
            )],
            Vec::new(),
        );
    }
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    let chain = lock_chain(&mut transaction, row.chain_id).await?;
    let chain = chain.ok_or_else(|| ApiFailure::not_found(format!("there is no run {id}")))?;
    let reason = reasons::marked_succeeded(&by, &request.note);
    let updated = ending::mark_succeeded(
        &mut transaction,
        id,
        &output,
        &reason,
        &by,
        &request.note,
        state.registry.on_event.is_some(),
    )
    .await?;
    let updated = updated.ok_or_else(|| ApiFailure::conflict("the run is no longer failed"))?;
    if !updated.without_children {
        ending::create_children(&mut transaction, &state.registry, &updated, chain).await?;
    }
    audit::record(
        &mut transaction,
        &by,
        AuditAction::MarkSucceeded,
        Some(&row.job_name),
        Some(id),
        None,
        json!({ "note": request.note }),
    )
    .await?;
    transaction.commit().await?;
    done("Marked as succeeded; what follows it has started.", Some(id), None)
}

/// `POST /runs/{id}/check-now`: a run that is waiting is looked at again at once.
pub(crate) async fn check_now(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    caller.require(Scope::Operate)?;
    let Found::Unfinished(run) = find_run(&state, id).await? else {
        return Err(ApiFailure::conflict("the run has already finished"));
    };
    let not_waiting =
        || ApiFailure::conflict("the run is not waiting on a check: it is running, or queued for another reason");
    // The preview refuses what the call would refuse.
    if !runs::waits_on_a_check(&run) {
        return Err(not_waiting());
    }
    if query.preview {
        return preview(vec![format!("Would make the waiting run of {} due now.", run.job_name)], Vec::new());
    }
    if !runs::check_now(&state.pool, id).await? {
        return Err(not_waiting());
    }
    let mut connection = state.pool.acquire().await?;
    audit::record(
        &mut connection,
        &caller.audit_name(),
        AuditAction::CheckNow,
        Some(&run.job_name),
        Some(id),
        None,
        json!({}),
    )
    .await?;
    done("The run is due now.", Some(id), None)
}

fn chain_cancelled_failure() -> ApiFailure {
    ApiFailure::conflict("the chain was cancelled; start the job again to begin a new chain")
}
