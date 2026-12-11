//! Runs: the one list of runs and a single run, and acting on a run: cancel, retry this step, mark
//! as succeeded, check now.

use crate::rpc::types::{AuditAction, Done, MarkSucceededRequest, Page, RunStatus, RunView, RunsQuery, StartedBy};
use chrono::{DateTime, Utc};
use serde_json::json;
use uuid::Uuid;

use super::{Acted, Actor, Error, Mode, Operations, bad_cursor, done, page_size, task};
use crate::reasons;
use crate::starting;
use crate::store::cancel::{self, Cancelled};
use crate::store::ending::{self, HistoryRow, lock_chain};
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
    fn parse(text: &str) -> Result<Cursor, Error> {
        let mut parts = text.splitn(3, '_');
        let (Some(kind), Some(micros), Some(id)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad_cursor());
        };
        let at = DateTime::from_timestamp_micros(micros.parse().map_err(|_| bad_cursor())?).ok_or_else(bad_cursor)?;
        let id = id.parse().map_err(|_| bad_cursor())?;
        match kind {
            "u" => Ok(Cursor::Unfinished(at, id)),
            "f" => Ok(Cursor::Finished(at, id)),
            _ => Err(bad_cursor()),
        }
    }

    fn text(&self) -> String {
        match self {
            Cursor::Unfinished(at, id) => format!("u_{}_{id}", at.timestamp_micros()),
            Cursor::Finished(at, id) => format!("f_{}_{id}", at.timestamp_micros()),
        }
    }
}

/// One list of runs: unfinished ones first, newest first, then finished ones, newest first.
pub(crate) async fn runs(ops: &Operations, query: &RunsQuery) -> Result<Page<RunView>, Error> {
    let limit = page_size(&query.page);
    let cursor = query.page.cursor.as_deref().map(Cursor::parse).transpose()?;
    if query.for_date.is_some() && query.task.is_none() {
        return Err(Error::BadRequest("filter by for_date only together with task".to_owned()));
    }
    let tasks = tasks_filter(ops, query)?;
    let filters = RunFilters {
        tasks: tasks.as_ref(),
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
        let rows = run_lists::unfinished(&ops.pool, &filters, before, limit + 1).await?;
        let examined = usize::try_from(limit).unwrap_or(usize::MAX);
        // The cursor marks the last row examined, kept or not, so a filtered-out page still pages on.
        if rows.len() > examined {
            let last = &rows[examined - 1];
            next = Some(Cursor::Unfinished(last.created_at, last.run_id).text());
        }
        let rows: Vec<RunRow> = rows.into_iter().take(examined).collect();
        for view in views::unfinished(&ops.pool, &ops.registry, rows).await? {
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
        let rows = run_lists::finished(&ops.pool, &filters, before, room + 1).await?;
        let more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > room;
        for row in rows.into_iter().take(usize::try_from(room).unwrap_or(0)) {
            items.push(views::finished(&ops.registry, row, None));
        }
        if more && let Some(last) = items.last() {
            next = last.finished_at.map(|at| Cursor::Finished(at, last.run_id).text());
        }
    }
    Ok(Page { items, next_cursor: next })
}

/// The tasks a list shows: every task, narrowed by `task` and `pipeline`.
fn tasks_filter(ops: &Operations, query: &RunsQuery) -> Result<Option<Vec<String>>, Error> {
    let mut tasks: Option<Vec<String>> = query.task.clone().map(|task| vec![task]);
    if let Some(pipeline) = &query.pipeline {
        let in_pipeline: Vec<String> = ops
            .registry
            .pipelines
            .get(pipeline)
            .ok_or_else(|| Error::NotFound(format!("there is no pipeline named {pipeline}")))?
            .iter()
            .map(|task| (*task).to_owned())
            .collect();
        tasks = Some(match tasks {
            Some(tasks) => tasks.into_iter().filter(|task| in_pipeline.contains(task)).collect(),
            None => in_pipeline,
        });
    }
    Ok(tasks)
}

/// One run, unfinished or finished, with its detail.
pub(crate) async fn run(ops: &Operations, id: Uuid) -> Result<RunView, Error> {
    if let Some(row) = runs::get(&ops.pool, id).await? {
        let detail =
            views::detail(&ops.pool, (id, row.chain_id), row.parents.clone(), &row.call_log, None, None).await?;
        let views = views::unfinished(&ops.pool, &ops.registry, vec![row]).await?;
        let mut view = views.into_iter().next().expect("one view for one row");
        view.detail = Some(detail);
        return Ok(view);
    }
    let row = history::get(&ops.pool, id).await?.ok_or_else(|| no_run(id))?;
    let detail = views::detail(
        &ops.pool,
        (id, row.chain_id),
        row.parents.clone(),
        &row.call_log,
        row.error_chain.clone(),
        row.stderr_tail.clone(),
    )
    .await?;
    Ok(views::finished(&ops.registry, row, Some(detail)))
}

/// Cancels an unfinished run; its `.after` children do not run.
pub(crate) async fn cancel_run(ops: &Operations, actor: &Actor, mode: Mode, id: Uuid) -> Result<Acted, Error> {
    let Found::Unfinished(run) = find_run(ops, id).await? else {
        return Err(Error::Conflict("the run has already finished".to_owned()));
    };
    if mode == Mode::Preview {
        let effect = match run.function_started_at {
            Some(started) => {
                let checkpoint = if run.checkpoint.is_some() {
                    "it has a checkpoint, which a new start does not use"
                } else {
                    "it has no checkpoint"
                };
                let ran_for = crate::units::format_duration((Utc::now() - started).to_std().unwrap_or_default());
                format!("Would stop {} after {ran_for} of work; {checkpoint}.", run.task_name)
            }
            None => format!("Would cancel the waiting run of {}.", run.task_name),
        };
        return Ok(Acted::preview(vec![effect, "Its .after children would not run.".to_owned()], Vec::new()));
    }
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    // The run keeps its chain while it is unfinished, so a chain that is gone means the run is too.
    let cancelled = match lock_chain(&mut transaction, run.chain_id).await? {
        Some(chain) => {
            cancel::cancel_run(&mut transaction, &ops.registry, run.run_id, &reasons::cancelled(by), by, chain).await?
        }
        None => Cancelled::Gone,
    };
    if cancelled == Cancelled::Gone {
        return Err(Error::Conflict("the run finished before it could be cancelled".to_owned()));
    }
    audit::record(
        &mut transaction,
        by,
        AuditAction::CancelRun,
        Some(&run.task_name),
        Some(run.run_id),
        None,
        json!({}),
    )
    .await?;
    transaction.commit().await?;
    match cancelled {
        Cancelled::Ended => Ok(Acted::done("Cancelled.", Some(run.run_id), None)),
        Cancelled::Asked => {
            Ok(Acted::done("Asked the worker to stop the run; it will within a heartbeat.", Some(run.run_id), None))
        }
        Cancelled::Gone => unreachable!("returned before auditing"),
    }
}

/// Runs a finished run's task again with the same input, in the same chain, which then continues.
pub(crate) async fn retry(ops: &Operations, actor: &Actor, mode: Mode, id: Uuid) -> Result<Acted, Error> {
    let Found::Finished(row) = find_run(ops, id).await? else {
        return Err(Error::Conflict("the run has not finished; cancel it first or wait".to_owned()));
    };
    let found = task(&ops.registry, &row.task_name)?;
    super::refuse_off(found)?;
    starting::refuse_dry_run(found, row.dry_run).map_err(|error| Error::BadInput(error.to_string()))?;
    if mode == Mode::Preview {
        let chain = chains::flags(&ops.pool, row.chain_id).await?;
        if chain.cancelled {
            return Err(chain_cancelled());
        }
        // The new run is for the same date, and obeys the task's date rules as any start, unless
        // its chain was started with `ignore_conditions`.
        let now = chrono::Utc::now();
        let (input, ignore) = (row.input.as_ref(), chain.ignores_conditions);
        let mut effects = super::start::date_effects(&ops.registry, found, input, row.for_date, ignore, None, now)?;
        effects.insert(
            0,
            format!(
                "Would run {} again with the same input in the same chain; children that have not run yet would then start.",
                row.task_name
            ),
        );
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let by = actor.audit_name();
    let limits = &found.spec.limits;
    // A linked run that ended before it was prepared has no input of its own; as a link run
    // again, it builds its input from what its parents handed over.
    let run_started_by =
        if row.input.is_none() && row.started_by == StartedBy::Link { StartedBy::Link } else { actor.started_by() };
    let run = NewRun {
        turn_key: row.turn_key.clone(),
        input: row.input.clone(),
        input_hash: row.input_hash.clone(),
        dry_run: row.dry_run,
        actor: Some(by.to_owned()),
        ..NewRun::new(
            &row.task_name,
            limits,
            run_started_by,
            Place::Chain { chain_id: row.chain_id, parents: row.parents.clone() },
            row.for_date,
        )
    };
    let mut transaction = ops.pool.begin().await?;
    let chain = lock_chain(&mut transaction, row.chain_id).await?;
    let chain = chain.ok_or_else(|| no_run(id))?;
    if chain.cancelled {
        return Err(chain_cancelled());
    }
    let created = runs::create(&mut transaction, &run).await?;
    audit::record(
        &mut transaction,
        by,
        AuditAction::Retry,
        Some(&row.task_name),
        Some(created.run_id()),
        None,
        json!({ "retried": row.run_id }),
    )
    .await?;
    transaction.commit().await?;
    Ok(Acted::done("Retrying this step in the same chain.", Some(created.run_id()), None))
}

/// After fixing data by hand, records a failed run as succeeded with `request.output`, and starts
/// what follows it.
pub(crate) async fn mark_succeeded(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    id: Uuid,
    request: MarkSucceededRequest,
) -> Result<Acted, Error> {
    if request.note.trim().is_empty() {
        return Err(Error::BadRequest("marking a run as succeeded needs a note saying why".to_owned()));
    }
    let Found::Finished(row) = find_run(ops, id).await? else {
        return Err(Error::Conflict("only a failed run can be marked as succeeded".to_owned()));
    };
    if row.status != RunStatus::Failed {
        return Err(Error::Conflict(format!("the run {}; only a failed run can be marked as succeeded", row.status)));
    }
    let found = task(&ops.registry, &row.task_name)?;
    let what = format!("the output type of {}", row.task_name);
    let output =
        crate::guard::guarded(&what, || (found.spec.normalize_output)(request.output, true)).map_err(|error| {
            Error::BadInput(format!("the output does not match {}'s output type: {error}", row.task_name))
        })?;
    // A run started without children starts none when it is marked, as when it ends.
    let children: Vec<&str> = if row.without_children {
        Vec::new()
    } else {
        ops.registry.children_created(&row.task_name, row.dry_run).map(|child| child.spec.name).collect()
    };
    if mode == Mode::Preview {
        let short = reasons::short(id);
        let effects = if children.is_empty() {
            vec![
                format!("Would record run {short} as succeeded, marked by you."),
                "Nothing would follow it.".to_owned(),
            ]
        } else {
            vec![format!(
                "Would record run {short} as succeeded, marked by you, and start what follows it: {}.",
                children.join(", ")
            )]
        };
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    let chain = lock_chain(&mut transaction, row.chain_id).await?;
    let chain = chain.ok_or_else(|| no_run(id))?;
    let reason = reasons::marked_succeeded(by, &request.note);
    let updated = ending::mark_succeeded(
        &mut transaction,
        id,
        &output,
        &reason,
        by,
        &request.note,
        ops.registry.on_event.is_some(),
    )
    .await?;
    let updated = updated.ok_or_else(|| Error::Conflict("the run is no longer failed".to_owned()))?;
    if !updated.without_children {
        ending::create_children(&mut transaction, &ops.registry, &updated, chain).await?;
    }
    audit::record(
        &mut transaction,
        by,
        AuditAction::MarkSucceeded,
        Some(&row.task_name),
        Some(id),
        None,
        json!({ "note": request.note }),
    )
    .await?;
    transaction.commit().await?;
    let said = if children.is_empty() {
        "Marked as succeeded; nothing follows it."
    } else {
        "Marked as succeeded; what follows it has started."
    };
    Ok(Acted::done(said, Some(id), None))
}

/// Makes a run that waits on a check due at once, so it is looked at again now.
pub(crate) async fn check_now(ops: &Operations, actor: &Actor, id: Uuid) -> Result<Done, Error> {
    let Found::Unfinished(run) = find_run(ops, id).await? else {
        return Err(Error::Conflict("the run has already finished".to_owned()));
    };
    let not_waiting =
        || Error::Conflict("the run is not waiting on a check: it is running, or queued for another reason".to_owned());
    if !runs::waits_on_a_check(&run) {
        return Err(not_waiting());
    }
    let mut transaction = ops.pool.begin().await?;
    if !runs::check_now(&mut *transaction, id).await? {
        return Err(not_waiting());
    }
    audit::record(
        &mut transaction,
        actor.audit_name(),
        AuditAction::CheckNow,
        Some(&run.task_name),
        Some(id),
        None,
        json!({}),
    )
    .await?;
    transaction.commit().await?;
    Ok(done("The run is due now.", Some(id), None))
}

/// The run, unfinished or finished.
enum Found {
    Unfinished(RunRow),
    Finished(HistoryRow),
}

async fn find_run(ops: &Operations, id: Uuid) -> Result<Found, Error> {
    let mut connection = ops.pool.acquire().await?;
    if let Some(row) = runs::get(&mut *connection, id).await? {
        return Ok(Found::Unfinished(row));
    }
    let row = history::get(&mut *connection, id).await?.ok_or_else(|| no_run(id))?;
    Ok(Found::Finished(row))
}

fn no_run(id: Uuid) -> Error {
    Error::NotFound(format!("there is no run {id}"))
}

fn chain_cancelled() -> Error {
    Error::Conflict("the chain was cancelled; start the task again to begin a new chain".to_owned())
}
