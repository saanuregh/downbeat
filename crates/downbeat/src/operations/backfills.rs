//! Backfills: a dated task run for each of its dates in a range. The list, starting one and
//! cancelling one.

use jiff::civil::Date;

use crate::rpc::types::{AuditAction, BackfillRequest, BackfillView, Done, Page, PageRequest};
use serde_json::json;

use super::{Acted, Actor, Error, Mode, Operations, done, id_cursor, page_of, page_size, task};
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::store::backfills::{self, BackfillRow, NewBackfill};
use crate::store::ending::lock_chain;
use crate::store::{audit, cancel};

/// The longest range one backfill covers, in days.
const MAX_DAYS: i32 = 3660;

/// Newest first, by id. The primary key serves the order and the cursor; the task filter is checked
/// on the way, and backfills are made by people, so there are few to pass over. With `task`, only
/// that task's backfills.
pub(crate) async fn backfills(
    ops: &Operations,
    task: Option<&str>,
    page: &PageRequest,
) -> Result<Page<BackfillView>, Error> {
    let size = page_size(page);
    let before = page.cursor.as_deref().map(id_cursor).transpose()?;
    let rows = backfills::page(&ops.pool, task, before, size + 1).await?;
    let items = rows.into_iter().map(backfill_view).collect();
    Ok(page_of(items, size, |backfill| backfill.backfill_id.to_string()))
}

/// One backfill of `task`, by id.
#[cfg(feature = "console")]
pub(crate) async fn backfill(ops: &Operations, task: &str, id: i64) -> Result<BackfillView, Error> {
    // The newest one of the task at or before `id`.
    let row = backfills::page(&ops.pool, Some(task), Some(id.saturating_add(1)), 1).await?.pop();
    row.filter(|row| row.backfill_id == id)
        .map(backfill_view)
        .ok_or_else(|| Error::NotFound(format!("there is no backfill {id} of {task}")))
}

fn backfill_view(row: BackfillRow) -> BackfillView {
    BackfillView {
        backfill_id: row.backfill_id,
        task: row.task_name,
        schedule: row.schedule,
        input: row.input,
        from: row.from_date,
        to: row.to_date,
        // `reached` is the day after the latest date started, so that date is the one before;
        // before any has started, it is the first date.
        reached: if row.reached > row.from_date {
            row.reached.yesterday().unwrap_or(row.reached)
        } else {
            row.from_date
        },
        state: row.state,
        reason: row.reason,
        continue_on_failure: row.continue_on_failure,
        created_by: row.created_by,
        created_at: row.created_at,
    }
}

/// Why a task cannot be backfilled as asked, the same in the engine and in the simulator.
pub(crate) fn refuse(
    task: &RegisteredTask,
    schedule: Option<&str>,
    has_input: bool,
    from: Date,
    to: Date,
) -> Result<(), String> {
    let name = task.spec.name;
    if task.spec.latest_date_only {
        return Err(format!("{name} runs for its latest date only, so it cannot be backfilled"));
    }
    if let Some(schedule) = schedule
        && !task.schedules.iter().any(|own| own == schedule)
    {
        return Err(format!("{schedule} is not one of {name}'s schedules"));
    }
    if task.spec.takes_input && !has_input && schedule.is_none() {
        return Err(format!("{name} takes an input: give `input`, or a `schedule` to take it from"));
    }
    if from > to {
        return Err("the range ends before it begins".to_owned());
    }
    // Each poll steps through the dates its task's `dates` rule turns off one by one, while it holds
    // the backfill's lock, so a mistyped year must not make one step go through centuries of them.
    if (to - from).get_days() >= MAX_DAYS {
        return Err(format!("a backfill covers at most {MAX_DAYS} days (about ten years); split a longer range"));
    }
    Ok(())
}

/// Starts a backfill of a task over a date range. Applied, it answers the backfill's id.
pub(crate) async fn start_backfill(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    request: BackfillRequest,
) -> Result<Acted, Error> {
    let found = task(&ops.registry, &request.task)?;
    super::refuse_off(found)?;
    let name = &request.task;
    refuse(found, request.schedule.as_deref(), request.input.is_some(), request.from, request.to)
        .map_err(Error::BadRequest)?;
    let input = match &request.input {
        Some(input) => Some(
            found
                .spec
                .keyed(input.clone(), true)
                .map_err(|error| Error::BadInput(format!("the input does not match {name}'s input type: {error}")))?
                .input,
        ),
        None => None,
    };
    let by = actor.audit_name();
    let backfill = NewBackfill {
        task: name,
        schedule: request.schedule.as_deref(),
        input: input.as_ref(),
        from: request.from,
        to: request.to,
        continue_on_failure: request.continue_on_failure,
        by,
    };
    // A request sent twice starts one backfill: the second is refused while the first runs.
    let already_running = || {
        Error::Conflict(format!(
            "the same backfill of {name} from {} to {} is already running",
            request.from, request.to
        ))
    };
    if mode == Mode::Preview {
        if backfills::running_same(&ops.pool, &backfill).await?.is_some() {
            return Err(already_running());
        }
        return Ok(Acted::preview(
            vec![format!(
                "Would run {name} for each of its dates from {} to {}, one date at a time.",
                request.from, request.to
            )],
            Vec::new(),
        ));
    }
    let mut transaction = ops.pool.begin().await?;
    let id = backfills::create(&mut transaction, &backfill).await.map_err(|error| match &error {
        sqlx::Error::Database(database) if database.constraint() == Some("backfill_once") => already_running(),
        _ => error.into(),
    })?;
    audit::record(
        &mut transaction,
        by,
        AuditAction::StartBackfill,
        Some(name),
        None,
        request.schedule.as_deref(),
        json!({ "backfill_id": id, "from": request.from, "to": request.to }),
    )
    .await?;
    transaction.commit().await?;
    Ok(Acted::done(format!("Backfilling {name} from {} to {}.", request.from, request.to), None, Some(id)))
}

/// Stops a backfill and cancels the date it is running now.
pub(crate) async fn cancel_backfill(ops: &Operations, actor: &Actor, id: i64) -> Result<Done, Error> {
    let task = backfills::task_of(&ops.pool, id)
        .await?
        .ok_or_else(|| Error::NotFound(format!("there is no backfill {id}")))?;
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    let chain = backfills::cancel(&mut transaction, id, &reasons::cancelled(by)).await?;
    let Some(chain) = chain else { return Err(Error::Conflict("the backfill is not running".to_owned())) };
    // A chain that pruning removed has nothing left to cancel.
    if let Some(chain) = chain
        && lock_chain(&mut transaction, chain).await?.is_some()
    {
        cancel::cancel_chain(&mut transaction, &ops.registry, chain, &reasons::cancelled_with_backfill(by), by).await?;
    }
    audit::record(
        &mut transaction,
        by,
        AuditAction::CancelBackfill,
        Some(&task),
        None,
        None,
        json!({ "backfill_id": id }),
    )
    .await?;
    transaction.commit().await?;
    Ok(done("The backfill is cancelled.", None, Some(id)))
}
