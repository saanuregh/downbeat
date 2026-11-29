//! Queues, pauses, backfills and the audit trail.

use super::{id_cursor, page_of, page_size};
use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Extension, Query, State as Extract};
use chrono::{DateTime, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{
    ActivePause, AuditEntry, BackfillState, BackfillView, Page, PauseView, QueueView, WorkerView,
};
use downbeat_api::with_defaults;
use serde::Deserialize;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, Failure};
use crate::api::views;
use crate::scheduler::backfill::BackfillRow;
use crate::store::runs::RunRow;

/// An audit row, as stored.
#[derive(sqlx::FromRow)]
struct AuditRow {
    audit_id: i64,
    at: DateTime<Utc>,
    actor: String,
    action: String,
    job_name: Option<String>,
    run_id: Option<Uuid>,
    schedule: Option<String>,
    detail: serde_json::Value,
}

pub(crate) async fn queues(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
) -> Answer<Vec<QueueView>> {
    caller.require(Scope::Read)?;
    // A caller limited to some jobs sees only their queues, and only their runs in them.
    let mut names: Vec<String> = state
        .registry
        .jobs
        .values()
        .filter(|job| caller.covers(job.spec.name))
        .map(|job| job.spec.policy.queue.to_owned())
        .collect();
    let covered: Option<Vec<String>> = caller.jobs.clone();
    names.sort();
    names.dedup();
    let workers: Vec<(String, serde_json::Value, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT worker_id, queues, build, last_seen_at FROM downbeat.worker WHERE role = 'worker' AND last_seen_at > now() - interval '1 minute'",
    )
    .fetch_all(&state.pool)
    .await?;
    let mut views = Vec::new();
    for name in names {
        let queued: Vec<RunRow> = sqlx::query_as(
            "SELECT * FROM downbeat.run WHERE queue = $1 AND state = 'queued' AND ($2::text[] IS NULL OR job_name = ANY($2))
              ORDER BY run_at LIMIT 500",
        )
        .bind(&name)
        .bind(&covered)
        .fetch_all(&state.pool)
        .await?;
        let running: i64 =
            sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE queue = $1 AND state = 'running' AND ($2::text[] IS NULL OR job_name = ANY($2))")
                .bind(&name)
                .bind(&covered)
                .fetch_one(&state.pool)
                .await?;
        let longest = queued.iter().map(|run| run.run_at).min().map(|at| (Utc::now() - at).num_seconds().max(0));
        let mut because: BTreeMap<String, i64> = BTreeMap::new();
        let count = i64::try_from(queued.len()).unwrap_or(i64::MAX);
        for view in views::unfinished(&state.pool, &state.registry, queued).await? {
            *because.entry(view.queued_because.map_or_else(String::new, |because| because.to_string())).or_default() +=
                1;
        }
        let serving = workers
            .iter()
            .filter_map(|(id, queues, build, seen)| {
                queues.get(&name).and_then(serde_json::Value::as_i64).map(|slots| {
                    with_defaults!(WorkerView {
                        worker_id: id.clone(),
                        slots,
                        build: build.clone(),
                        last_seen_at: *seen,
                    })
                })
            })
            .collect();
        views.push(with_defaults!(QueueView {
            paused: views::pause_of(&state.pool, "queue", &name).await?,
            name,
            queued: count,
            running,
            queued_because: because,
            longest_wait_seconds: longest,
            workers: serving,
        }));
    }
    Ok(Json(views))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PausesQuery {
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct PauseRow {
    kind: String,
    name: String,
    paused_by: String,
    note: String,
    until: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

/// `GET /pauses`: the active pauses, by kind and then name, which the primary key orders, so the
/// pause of everything comes first. A caller limited to some jobs sees the pauses of queues and of
/// everything, and of its own jobs and their schedules.
pub(crate) async fn pauses(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<PausesQuery>,
) -> Answer<Page<ActivePause>> {
    caller.require(Scope::Read)?;
    let schedules: Option<Vec<&str>> = caller.jobs.as_ref().map(|_| {
        state
            .registry
            .schedules
            .values()
            .filter(|schedule| caller.covers(schedule.job))
            .map(|schedule| schedule.name.as_str())
            .collect()
    });
    let size = page_size(query.limit);
    let after = query
        .cursor
        .as_deref()
        .map(|text| text.split_once('/').ok_or_else(|| Failure::bad_request("the cursor is not one this API returned")))
        .transpose()?;
    let rows: Vec<PauseRow> = sqlx::query_as(
        "SELECT kind, name, paused_by, note, until, created_at FROM downbeat.pause
          WHERE (until IS NULL OR until > now())
            AND (kind IN ('queue', 'all')
                 OR (kind = 'job' AND ($1::text[] IS NULL OR name = ANY($1)))
                 OR (kind = 'schedule' AND ($2::text[] IS NULL OR name = ANY($2))))
            AND ($3::text IS NULL OR (kind, name) > ($3, $4::text))
          ORDER BY kind, name LIMIT $5",
    )
    .bind(&caller.jobs)
    .bind(&schedules)
    .bind(after.map(|(kind, _)| kind))
    .bind(after.map(|(_, name)| name))
    .bind(size + 1)
    .fetch_all(&state.pool)
    .await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let kind = serde_json::from_value(serde_json::Value::String(row.kind.clone())).map_err(|_| {
                Failure::new(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    downbeat_api::types::ErrorCode::Internal,
                    format!("the database holds a pause of an unknown kind {}", row.kind),
                )
            })?;
            let pause = with_defaults!(PauseView {
                by: row.paused_by,
                note: row.note,
                until: row.until,
                since: row.created_at
            });
            Ok(with_defaults!(ActivePause { kind, name: row.name, pause }))
        })
        .collect::<Result<_, Failure>>()?;
    Ok(Json(page_of(items, size, |item: &ActivePause| format!("{}/{}", item.kind.as_str(), item.name))))
}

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
    let mut jobs = caller.jobs.clone();
    if let Some(job) = &query.job {
        caller.require_job(job)?;
        jobs = Some(vec![job.clone()]);
    }
    let size = page_size(query.limit);
    let before = query.cursor.as_deref().map(id_cursor).transpose()?;
    let rows: Vec<BackfillRow> = sqlx::query_as(
        "SELECT * FROM downbeat.backfill
          WHERE ($1::text[] IS NULL OR job_name = ANY($1)) AND ($2::bigint IS NULL OR backfill_id < $2)
          ORDER BY backfill_id DESC LIMIT $3",
    )
    .bind(&jobs)
    .bind(before)
    .bind(size + 1)
    .fetch_all(&state.pool)
    .await?;
    let items = rows.into_iter().map(backfill_view).collect();
    Ok(Json(page_of(items, size, |backfill| backfill.backfill_id.to_string())))
}

pub(crate) fn backfill_view(row: BackfillRow) -> BackfillView {
    with_defaults!(BackfillView {
        backfill_id: row.backfill_id,
        job: row.job_name,
        schedule: row.schedule,
        from: row.from_date,
        to: row.to_date,
        reached: row.next_date,
        state: BackfillState::from(row.state.as_str()),
        reason: row.reason,
        continue_on_failure: row.continue_on_failure,
        created_by: row.created_by,
        created_at: row.created_at,
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct AuditQuery {
    limit: Option<i64>,
    /// The previous page's `next_cursor`, as every list takes it.
    cursor: Option<String>,
    /// The same, under the name this list first used; the console's Audit screen still sends it.
    before: Option<i64>,
}

pub(crate) async fn audit(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<AuditQuery>,
) -> Answer<Page<AuditEntry>> {
    caller.require(Scope::Read)?;
    let size = page_size(query.limit);
    let before = match (query.cursor.as_deref().map(id_cursor).transpose()?, query.before) {
        (Some(_), Some(_)) => return Err(Failure::bad_request("give cursor or before, not both")),
        (cursor, before) => cursor.or(before),
    };
    let rows: Vec<AuditRow> = sqlx::query_as(
        "SELECT audit_id, at, actor, action, job_name, run_id, schedule, detail FROM downbeat.audit
          WHERE ($1::bigint IS NULL OR audit_id < $1) AND ($3::text[] IS NULL OR job_name = ANY($3))
          ORDER BY audit_id DESC LIMIT $2",
    )
    .bind(before)
    .bind(size + 1)
    .bind(&caller.jobs)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<AuditEntry> = rows
        .into_iter()
        .map(|row| {
            with_defaults!(AuditEntry {
                audit_id: row.audit_id,
                at: row.at,
                actor: row.actor,
                action: row.action,
                job: row.job_name,
                run_id: row.run_id,
                schedule: row.schedule,
                detail: row.detail,
            })
        })
        .collect();
    Ok(Json(page_of(items, size, |entry| entry.audit_id.to_string())))
}
