//! Queues, pauses, backfills and the audit trail.

use super::{id_cursor, page_of, page_size};
use std::collections::{BTreeMap, HashMap};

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

/// A queued run, with how many runs are queued in its queue.
#[derive(sqlx::FromRow)]
struct QueuedRun {
    #[sqlx(flatten)]
    run: RunRow,
    queued_in_queue: i64,
}

pub(crate) async fn queues(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
) -> Answer<Vec<QueueView>> {
    caller.require(Scope::Read)?;
    let mut names: Vec<String> = state.registry.jobs.values().map(|job| job.spec.policy.queue.to_owned()).collect();
    names.sort();
    names.dedup();
    let workers: Vec<(String, serde_json::Value, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT worker_id, queues, build, last_seen_at FROM downbeat.worker WHERE last_seen_at > now() - interval '1 minute'",
    )
    .fetch_all(&state.pool)
    .await?;
    let mut paused_queues = views::active_pauses_of_kind(&state.pool, "queue", &names).await?;
    // The reasons come from each queue's 500 queued runs that have waited longest, so the list
    // stays bounded however long a queue grows. The count is taken in the same statement, so it
    // sees the same runs as the reasons.
    let sample: Vec<QueuedRun> = sqlx::query_as(
        "SELECT r.*, c.queued_in_queue FROM unnest($1::text[]) AS q(name)
          CROSS JOIN LATERAL (SELECT count(*) AS queued_in_queue FROM downbeat.run
                               WHERE queue = q.name AND state = 'queued') c
          CROSS JOIN LATERAL (SELECT * FROM downbeat.run WHERE queue = q.name AND state = 'queued'
                               ORDER BY run_at LIMIT 500) r",
    )
    .bind(&names)
    .fetch_all(&state.pool)
    .await?;
    let running: HashMap<String, i64> = sqlx::query_as(
        "SELECT queue, count(*) FROM downbeat.run WHERE queue = ANY($1) AND state = 'running' GROUP BY queue",
    )
    .bind(&names)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    let mut queued_in: HashMap<String, (i64, DateTime<Utc>)> = HashMap::new();
    for QueuedRun { run, queued_in_queue } in &sample {
        queued_in
            .entry(run.queue.clone())
            .and_modify(|(_, oldest)| *oldest = (*oldest).min(run.run_at))
            .or_insert((*queued_in_queue, run.run_at));
    }
    let queued: Vec<RunRow> = sample.into_iter().map(|row| row.run).collect();
    let run_queues: Vec<String> = queued.iter().map(|run| run.queue.clone()).collect();
    let mut because: HashMap<String, BTreeMap<String, i64>> = HashMap::new();
    for (queue, view) in run_queues.into_iter().zip(views::unfinished(&state.pool, &state.registry, queued).await?) {
        let reason = view.queued_because.map_or_else(String::new, |because| because.to_string());
        *because.entry(queue).or_default().entry(reason).or_default() += 1;
    }
    let mut views = Vec::new();
    for name in names {
        let because = because.remove(&name).unwrap_or_default();
        let queued = queued_in.get(&name).map_or(0, |(count, _)| *count);
        let longest = queued_in.get(&name).map(|(_, oldest)| (Utc::now() - *oldest).num_seconds().max(0));
        let running = running.get(&name).copied().unwrap_or(0);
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
            paused: paused_queues.remove(&name),
            name,
            queued,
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
        .map(|text| text.split_once('/').ok_or_else(|| Failure::bad_request("the cursor is not one this API returned")))
        .transpose()?;
    let rows: Vec<PauseRow> = sqlx::query_as(
        "SELECT kind, name, paused_by, note, until, created_at FROM downbeat.pause
          WHERE (until IS NULL OR until > now())
            AND ($1::text IS NULL OR (kind, name) > ($1, $2::text))
          ORDER BY kind, name LIMIT $3",
    )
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
    let size = page_size(query.limit);
    let before = query.cursor.as_deref().map(id_cursor).transpose()?;
    let rows: Vec<BackfillRow> = sqlx::query_as(
        "SELECT * FROM downbeat.backfill
          WHERE ($1::text IS NULL OR job_name = $1) AND ($2::bigint IS NULL OR backfill_id < $2)
          ORDER BY backfill_id DESC LIMIT $3",
    )
    .bind(&query.job)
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
        input: row.input,
        from: row.from_date,
        to: row.to_date,
        // `next_date` is the day after the latest date started, so that date is the one before;
        // before any has started, it is the first date.
        reached: if row.next_date > row.from_date {
            row.next_date.pred_opt().unwrap_or(row.next_date)
        } else {
            row.from_date
        },
        state: BackfillState::from(row.state.as_str()),
        reason: row.reason,
        continue_on_failure: row.continue_on_failure,
        created_by: row.created_by,
        created_at: row.created_at,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    limit: Option<i64>,
    /// The previous page's `next_cursor`, as every list takes it.
    cursor: Option<String>,
}

pub(crate) async fn audit(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<AuditQuery>,
) -> Answer<Page<AuditEntry>> {
    caller.require(Scope::Read)?;
    let size = page_size(query.limit);
    let before = query.cursor.as_deref().map(id_cursor).transpose()?;
    let rows: Vec<AuditRow> = sqlx::query_as(
        "SELECT audit_id, at, actor, action, job_name, run_id, schedule, detail FROM downbeat.audit
          WHERE ($1::bigint IS NULL OR audit_id < $1)
          ORDER BY audit_id DESC LIMIT $2",
    )
    .bind(before)
    .bind(size + 1)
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
