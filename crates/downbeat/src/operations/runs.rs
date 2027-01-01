//! Runs: the one list of runs and a single run, and acting on a run: cancel, retry this step, mark
//! as succeeded, check now.

#[cfg(feature = "console")]
use crate::rpc::types::SkippedBecause;
use crate::rpc::types::{Done, MarkSucceededRequest, Page, RunStatus, RunView, RunsQuery, StartedBy};
use jiff::Timestamp;
use serde_json::json;
use uuid::Uuid;

use super::{Acted, Error, Mode, Operations, Permit, bad_cursor, done, page_size, task};
use crate::access::Action;
use crate::reasons;
use crate::starting;
use crate::store::cancel::{self, Cancelled};
use crate::store::ending::{self, lock_chain};
use crate::store::run_lists::{self, Half, ListedRunRow, ReadRun, RunFilters};
use crate::store::runs::{self, NewRun, Place, RunRow};
use crate::store::{audit, chains, history};
use crate::views;

/// Where a page of runs continues: in the unfinished runs, in the finished ones, or at the start of the
/// finished ones, after a page the unfinished runs filled.
enum Cursor {
    Unfinished(Timestamp, Uuid),
    Finished(Timestamp, Uuid),
    FinishedFromNewest,
}

impl Cursor {
    fn parse(text: &str) -> Result<Cursor, Error> {
        if text == "f" {
            return Ok(Cursor::FinishedFromNewest);
        }
        let mut parts = text.splitn(3, '_');
        let (Some(kind), Some(micros), Some(id)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad_cursor());
        };
        let at = Timestamp::from_microsecond(micros.parse().map_err(|_| bad_cursor())?).map_err(|_| bad_cursor())?;
        let id = id.parse().map_err(|_| bad_cursor())?;
        match kind {
            "u" => Ok(Cursor::Unfinished(at, id)),
            "f" => Ok(Cursor::Finished(at, id)),
            _ => Err(bad_cursor()),
        }
    }

    fn text(&self) -> String {
        match self {
            Cursor::Unfinished(at, id) => format!("u_{}_{id}", at.as_microsecond()),
            Cursor::Finished(at, id) => format!("f_{}_{id}", at.as_microsecond()),
            Cursor::FinishedFromNewest => "f".to_owned(),
        }
    }
}

/// What the console narrows a list of runs by beside the API's own filters.
#[derive(Debug, Default)]
pub(crate) struct Narrowing {
    /// Only runs of these tasks.
    pub(crate) tasks: Option<Vec<String>>,
    /// Only runs that need attention.
    pub(crate) needs_attention: bool,
}

/// One list of runs: unfinished ones first, newest first, then finished ones, newest first.
pub(crate) async fn runs(ops: &Operations, query: &RunsQuery) -> Result<Page<RunView>, Error> {
    runs_narrowed(ops, query, Narrowing::default()).await
}

/// As [`runs`], narrowed by more than the API's own filters.
pub(crate) async fn runs_narrowed(
    ops: &Operations,
    query: &RunsQuery,
    narrowing: Narrowing,
) -> Result<Page<RunView>, Error> {
    let Narrowing { tasks: only, needs_attention } = narrowing;
    let limit = page_size(&query.page);
    let cursor = query.page.cursor.as_deref().map(Cursor::parse).transpose()?;
    if query.for_date.is_some() && query.task.is_none() {
        return Err(Error::BadRequest("filter by for_date only together with task".to_owned()));
    }
    let tasks = tasks_filter(ops, query, only)?;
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
        needs_attention,
    };
    let wants_unfinished = query.status.is_none_or(RunStatus::is_unfinished)
        && query.skipped_because.is_none()
        && query.failed_because.is_none()
        && !needs_attention;
    let wants_finished = query.status.is_none_or(|status| !status.is_unfinished()) && query.queued_because.is_none();

    let mut items = Vec::new();
    let mut next = None;
    if wants_unfinished && !matches!(cursor, Some(Cursor::Finished(..) | Cursor::FinishedFromNewest)) {
        let before = match &cursor {
            Some(Cursor::Unfinished(at, id)) => Some((*at, *id)),
            _ => None,
        };
        let mut read = run_lists::page(&ops.pool, Half::Unfinished, &filters, before, limit + 1).await?;
        let examined = usize::try_from(limit).unwrap_or(usize::MAX);
        // The cursor marks the last row examined, kept or not, so a filtered-out page still pages on.
        if read.len() > examined {
            read.truncate(examined);
            next = read.last().map(|last| Cursor::Unfinished(last.row.created_at, last.row.run_id).text());
        }
        let read_at = read.first().map(|run| run.read_at);
        let rows = read.into_iter().map(|run| run.row).collect();
        for view in views::unfinished(&ops.pool, &ops.registry, rows, read_at).await? {
            if query.queued_because.is_none_or(|because| view.queued_because == Some(because)) {
                items.push(view);
            }
        }
    }
    let shown = i64::try_from(items.len()).unwrap_or(i64::MAX);
    if next.is_none() && wants_finished {
        if shown >= limit {
            // The unfinished runs filled the page: the finished ones start the next, if there are any.
            let any = !run_lists::page(&ops.pool, Half::Finished, &filters, None, 1).await?.is_empty();
            next = any.then(|| Cursor::FinishedFromNewest.text());
        } else {
            let room = limit - shown;
            let before = match &cursor {
                Some(Cursor::Finished(at, id)) => Some((*at, *id)),
                _ => None,
            };
            let rows = run_lists::page(&ops.pool, Half::Finished, &filters, before, room + 1).await?;
            let more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > room;
            // A run that ended between the two reads is in both: it is listed as it ended.
            items.retain(|shown: &RunView| rows.iter().all(|run| run.row.run_id != shown.run_id));
            for run in rows.into_iter().take(usize::try_from(room).unwrap_or(0)) {
                items.push(views::listed_run(&ops.registry, run.row));
            }
            if more && let Some(last) = items.last() {
                next = last.finished_at.map(|at| Cursor::Finished(at, last.run_id).text());
            }
        }
    }
    Ok(Page { items, next_cursor: next })
}

/// The tasks a list shows: every task, narrowed by `task`, by `pipeline` and to `only` these.
fn tasks_filter(ops: &Operations, query: &RunsQuery, only: Option<Vec<String>>) -> Result<Option<Vec<String>>, Error> {
    let both = |tasks: Option<Vec<String>>, more: Vec<String>| match tasks {
        Some(tasks) => tasks.into_iter().filter(|task| more.contains(task)).collect(),
        None => more,
    };
    let mut tasks: Option<Vec<String>> = query.task.clone().map(|task| vec![task]);
    if let Some(only) = only {
        tasks = Some(both(tasks, only));
    }
    if let Some(pipeline) = &query.pipeline {
        let in_pipeline: Vec<String> = ops
            .registry
            .pipelines
            .get(pipeline)
            .ok_or_else(|| Error::NotFound(format!("there is no pipeline named {pipeline}")))?
            .iter()
            .map(|task| (*task).to_owned())
            .collect();
        tasks = Some(both(tasks, in_pipeline));
    }
    Ok(tasks)
}

/// One run, unfinished or finished, with its detail.
pub(crate) async fn run(ops: &Operations, id: Uuid) -> Result<RunView, Error> {
    let ReadRun { row, read_at } = run_lists::one(&ops.pool, id).await?.ok_or_else(|| no_run(id))?;
    let detail = Some(views::detail(&ops.pool, &row).await?);
    let view = if row.status.is_unfinished() {
        let views = views::unfinished(&ops.pool, &ops.registry, vec![ListedRunRow::from(row)], Some(read_at)).await?;
        views.into_iter().next().expect("one view for one row")
    } else {
        views::run(&ops.registry, row)
    };
    Ok(RunView { detail, ..view })
}

/// The id of the newest run whose short id, as [`reasons::short`] writes it, is `short`.
#[cfg(feature = "console")]
pub(crate) async fn run_by_short_id(ops: &Operations, short: &str) -> Result<Uuid, Error> {
    run_lists::by_short_id(&ops.pool, short).await?.ok_or_else(|| Error::NotFound(format!("there is no run {short}")))
}

/// Cancels an unfinished run; its `.after` children do not run.
pub(crate) async fn cancel_run(ops: &Operations, by: &Permit, mode: Mode, id: Uuid) -> Result<Acted, Error> {
    by.require_any(Action::CancelRun)?;
    let ReadRun { row: run, read_at } =
        run_lists::one(&ops.pool, id).await?.ok_or_else(|| by.missing_target(Action::CancelRun, || no_run(id)))?;
    let permission = by.allowed_on_task(&ops.registry, Action::CancelRun, &run.task_name)?;
    if !run.status.is_unfinished() {
        return Err(Error::Conflict("the run has already finished".to_owned()));
    }
    if mode == Mode::Preview {
        let effect = match run.function_started_at {
            Some(started) => {
                let checkpoint = if run.checkpoint.is_some() {
                    "it has a checkpoint, which a new start does not use"
                } else {
                    "it has no checkpoint"
                };
                let ran_for = crate::units::format_duration(crate::time::elapsed(started, read_at));
                format!("Would stop {} after {ran_for} of work; {checkpoint}.", run.task_name)
            }
            None => format!("Would cancel the waiting run of {}.", run.task_name),
        };
        return Ok(Acted::preview(vec![effect, "Its .after children would not run.".to_owned()], Vec::new()));
    }
    let actor = permission.audit_name();
    let mut transaction = ops.pool.begin().await?;
    // The run keeps its chain while it is unfinished, so a chain that is gone means the run is too.
    let cancelled = match lock_chain(&mut transaction, run.chain_id).await? {
        Some(chain) => {
            cancel::cancel_run(&mut transaction, &ops.registry, run.run_id, &reasons::cancelled(actor), actor, &chain)
                .await?
        }
        None => Cancelled::Gone,
    };
    if cancelled == Cancelled::Gone {
        return Err(Error::Conflict("the run finished before it could be cancelled".to_owned()));
    }
    audit::record(&mut transaction, &permission, Some(&run.task_name), Some(run.run_id), None, json!({})).await?;
    transaction.commit().await?;
    match cancelled {
        Cancelled::Ended => Ok(Acted::done("Cancelled.", Some(run.run_id), None)),
        Cancelled::Asked => {
            Ok(Acted::done("Asked the worker to stop the run; it will within a heartbeat.", Some(run.run_id), None))
        }
        Cancelled::Gone => unreachable!("returned before auditing"),
    }
}

/// Whether the console offers to retry a run that ended so: it left its work not done, and no person chose that.
#[cfg(feature = "console")]
pub(crate) fn may_retry(status: RunStatus, skipped_because: Option<SkippedBecause>) -> bool {
    status != RunStatus::Cancelled && crate::backfill::leaves_not_done(status, skipped_because)
}

/// Runs a finished run's task again with the same input, in the same chain, which then continues.
pub(crate) async fn retry(ops: &Operations, by: &Permit, mode: Mode, id: Uuid) -> Result<Acted, Error> {
    by.require_any(Action::Retry)?;
    let row = runs::get(&ops.pool, id).await?.ok_or_else(|| by.missing_target(Action::Retry, || no_run(id)))?;
    let permission = by.allowed_on_task(&ops.registry, Action::Retry, &row.task_name)?;
    if row.status.is_unfinished() {
        return Err(Error::Conflict("the run has not finished; cancel it first or wait".to_owned()));
    }
    let found = task(&ops.registry, &row.task_name)?;
    super::refuse_off(found)?;
    starting::refuse_dry_run(found, row.dry_run).map_err(Error::BadInput)?;
    if mode == Mode::Preview {
        let chain = chains::flags(&ops.pool, row.chain_id, &row.task_name).await?;
        if chain.cancelled {
            return Err(chain_cancelled());
        }
        refuse_unfinished_in_chain(&ops.pool, &row).await?;
        // The new run is for the same date, and obeys the task's date rules as any start, unless
        // its chain was started with `ignore_conditions` or its backfill lifts them for the task.
        let now = crate::store::database_now(&ops.pool).await?;
        let (input, ignore) = (row.input.as_ref(), chain.ignores_conditions);
        let mut effects =
            super::start_preview::date_effects(&ops.registry, found, input, row.for_date, ignore, None, now)?;
        let again = format!("Would run {} again with the same input in the same chain", row.task_name);
        if row.without_children {
            effects.splice(
                0..0,
                [format!("{again}."), "Nothing would follow it: it was started without children.".to_owned()],
            );
        } else {
            effects.insert(0, format!("{again}; children that have not run yet would then start."));
        }
        // The page or answer it was chosen from may be old.
        if let Some(already) = history::latest_retries(&ops.pool, &[row.run_id]).await?.pop() {
            effects.insert(0, reasons::already_retried(already.run.actor.as_deref(), already.run.status));
        }
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let actor = permission.audit_name();
    let limits = &found.spec.limits;
    // A linked run that ended before it was prepared has no input of its own; as a link run
    // again, it builds its input from what its parents handed over.
    let run_started_by = if row.input.is_none() && row.started_by == StartedBy::Link {
        StartedBy::Link
    } else {
        permission.started_by()
    };
    let mut transaction = ops.pool.begin().await?;
    let chain = lock_chain(&mut transaction, row.chain_id).await?;
    let chain = chain.ok_or_else(|| no_run(id))?;
    if chain.cancelled {
        return Err(chain_cancelled());
    }
    // Under the chain's lock, so two retries sent at once start one run.
    refuse_unfinished_in_chain(&mut *transaction, &row).await?;
    let run = NewRun {
        turn_key: row.turn_key.clone(),
        input: row.input.clone(),
        input_hash: row.input_hash.clone(),
        dry_run: row.dry_run,
        without_children: row.without_children,
        // Asked for by the backfill that made the chain, for every run of the task in it.
        ignore_conditions: chain.choices.ignores_conditions_of(&row.task_name),
        actor: Some(actor.to_owned()),
        ..NewRun::new(
            &row.task_name,
            limits,
            run_started_by,
            Place::Chain { chain_id: row.chain_id, parents: row.parents.clone() },
            row.for_date,
        )
    };
    let created = runs::create(&mut transaction, &run).await?;
    audit::record(
        &mut transaction,
        &permission,
        Some(&row.task_name),
        Some(created.run_id()),
        None,
        json!({ "retried": row.run_id }),
    )
    .await?;
    transaction.commit().await?;
    Ok(Acted::done("Retrying this step in the same chain.", Some(created.run_id()), None))
}

/// After fixing data by hand, records a failed run as succeeded with `request.output`, wakes the
/// runs that wait for it, and starts what follows it.
pub(crate) async fn mark_succeeded(
    ops: &Operations,
    by: &Permit,
    mode: Mode,
    id: Uuid,
    request: MarkSucceededRequest,
) -> Result<Acted, Error> {
    by.require_any(Action::MarkSucceeded)?;
    let Some(row) = runs::get(&ops.pool, id).await? else {
        return Err(by.missing_target(Action::MarkSucceeded, || {
            require_mark_note(&request.note).err().unwrap_or_else(|| no_run(id))
        }));
    };
    let permission = by.allowed_on_task(&ops.registry, Action::MarkSucceeded, &row.task_name)?;
    require_mark_note(&request.note)?;
    if row.status.is_unfinished() {
        return Err(Error::Conflict("only a failed run can be marked as succeeded".to_owned()));
    }
    if row.status != RunStatus::Failed {
        return Err(Error::Conflict(format!("the run {}; only a failed run can be marked as succeeded", row.status)));
    }
    let found = task(&ops.registry, &row.task_name)?;
    let what = format!("the output type of {}", row.task_name);
    let output =
        crate::guard::guarded(&what, || (found.spec.normalize_output)(request.output, true)).map_err(|error| {
            Error::BadInput(format!("the output does not match {}'s output type: {error}", row.task_name))
        })?;
    // A run started without children starts none when it is marked, as when it ends, and one in a
    // backfill's chain none that the backfill leaves out.
    let children: Vec<&str> = if row.without_children {
        Vec::new()
    } else {
        let left_out = chains::get(&ops.pool, row.chain_id).await?.map_or_default(|chain| chain.leave_out);
        let children = ops.registry.children_created(&row.task_name, row.dry_run).map(|child| child.spec.name);
        children.filter(|child| !left_out.iter().any(|name| name == child)).collect()
    };
    // A dry run's success meets no wait, so it wakes nothing.
    let waiters = if row.dry_run { &[][..] } else { ops.registry.waiters_of(&row.task_name) };
    if mode == Mode::Preview {
        let short = reasons::short(id);
        let mut effects = if children.is_empty() {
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
        if !waiters.is_empty() {
            let (woken, more_woken) = ending::woken_runs(&ops.pool, waiters, row.for_date).await?;
            effects.extend(reasons::would_wake(&woken, more_woken));
        }
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let actor = permission.audit_name();
    let mut transaction = ops.pool.begin().await?;
    let chain = lock_chain(&mut transaction, row.chain_id).await?;
    let chain = chain.ok_or_else(|| no_run(id))?;
    let reason = reasons::marked_succeeded(actor, &request.note);
    let updated = ending::mark_succeeded(
        &mut transaction,
        id,
        &output,
        &reason,
        actor,
        &request.note,
        ops.registry.on_event.is_some(),
        waiters,
    )
    .await?;
    let updated = updated.ok_or_else(|| Error::Conflict("the run is no longer failed".to_owned()))?;
    let created = if updated.without_children {
        0
    } else {
        ending::create_children(&mut transaction, &ops.registry, &updated, &chain).await?
    };
    audit::record(&mut transaction, &permission, Some(&row.task_name), Some(id), None, json!({ "note": request.note }))
        .await?;
    transaction.commit().await?;
    let said = match (children.len(), created) {
        (0, _) => "Marked as succeeded; nothing follows it.",
        (_, 0) => {
            "Marked as succeeded; nothing more has started: what follows it is in the chain already, waits for \
             another run, or was cancelled with the chain."
        }
        (all, created) if created < all => {
            "Marked as succeeded; part of what follows it has started. The rest is in the chain already or waits \
             for another run."
        }
        _ => "Marked as succeeded; what follows it has started.",
    };
    Ok(Acted::done(said, Some(id), None))
}

/// Makes a run that waits on a check due at once, so it is looked at again now.
pub(crate) async fn check_now(ops: &Operations, by: &Permit, id: Uuid) -> Result<Done, Error> {
    by.require_any(Action::CheckNow)?;
    let run = runs::get(&ops.pool, id).await?.ok_or_else(|| by.missing_target(Action::CheckNow, || no_run(id)))?;
    let permission = by.allowed_on_task(&ops.registry, Action::CheckNow, &run.task_name)?;
    if !run.status.is_unfinished() {
        return Err(Error::Conflict("the run has already finished".to_owned()));
    }
    let mut transaction = ops.pool.begin().await?;
    if !runs::check_now(&mut *transaction, id).await? {
        return Err(Error::Conflict(
            "the run is not waiting on a check: it is running, or queued for another reason".to_owned(),
        ));
    }
    audit::record(&mut transaction, &permission, Some(&run.task_name), Some(id), None, json!({})).await?;
    transaction.commit().await?;
    Ok(done("The run is due now.", Some(id), None))
}

/// Refuses a retry while the run's task has an unfinished run in its chain, such as an earlier retry.
async fn refuse_unfinished_in_chain(executor: impl sqlx::PgExecutor<'_>, row: &RunRow) -> Result<(), Error> {
    let unfinished = runs::tasks_unfinished_in_chain(executor, row.chain_id).await?;
    if unfinished.contains(&row.task_name) {
        return Err(Error::Conflict(format!(
            "{} already has an unfinished run in this chain; wait for it or cancel it first",
            row.task_name
        )));
    }
    Ok(())
}

fn require_mark_note(note: &str) -> Result<(), Error> {
    if note.trim().is_empty() {
        return Err(Error::BadRequest("marking a run as succeeded needs a note saying why".to_owned()));
    }
    Ok(())
}

fn no_run(id: Uuid) -> Error {
    Error::NotFound(format!("there is no run {id}"))
}

fn chain_cancelled() -> Error {
    Error::Conflict("the chain was cancelled; start the task again to begin a new chain".to_owned())
}
