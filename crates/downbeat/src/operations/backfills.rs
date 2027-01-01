//! Backfills: a dated task run for each of its dates in a range. The list, previewing, starting and
//! cancelling one.

use std::sync::Arc;

use jiff::civil::Date;

use crate::rpc::types::{BackfillRequest, BackfillView, Done, Page, PageRequest};
use serde_json::{Value, json};

use super::{Acted, Error, Mode, Operations, Permission, Permit, done, id_cursor, no_task, page_of, page_size, task};
use crate::access::Action;
use crate::backfill::asked::Asked;
use crate::backfill::choices::Choices;
use crate::backfill::input_of;
use crate::backfill::plan::Plan;
use crate::chain_plan::NotAnswered;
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
    stored(ops, Some(task), id).await.map(backfill_view)
}

/// One backfill, by id; with `task`, only one of that task.
pub(super) async fn stored(ops: &Operations, task: Option<&str>, id: i64) -> Result<BackfillRow, Error> {
    // The newest one at or before `id`.
    let row = backfills::page(&ops.pool, task, Some(id.saturating_add(1)), 1).await?.pop();
    row.filter(|row| row.backfill_id == id).ok_or_else(|| {
        let of_task = task.map_or_default(|task| format!(" of {task}"));
        Error::NotFound(format!("there is no backfill {id}{of_task}"))
    })
}

pub(super) fn backfill_view(row: BackfillRow) -> BackfillView {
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
        only_missing: row.only_missing,
        run_first: row.choices.run_first,
        ignore_conditions_of: row.choices.ignore_conditions_of,
        leave_out: row.choices.leave_out,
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

/// The input a backfill request gives and what it chose for the tasks, as they are stored, once the
/// whole request is known to be good.
fn checked(ops: &Operations, request: &BackfillRequest) -> Result<(Option<Value>, Choices), Error> {
    let found = task(&ops.registry, &request.task)?;
    super::refuse_off(found)?;
    refuse(found, request.schedule.as_deref(), request.input.is_some(), request.from, request.to)
        .map_err(Error::BadRequest)?;
    let choices = Choices::of(request);
    choices.refuse(&ops.registry, found).map_err(Error::BadRequest)?;
    let Some(input) = request.input.clone() else { return Ok((None, choices)) };
    let keyed = found
        .spec
        .keyed(input, true)
        .map_err(|error| Error::BadInput(format!("the input does not match {}'s input type: {error}", request.task)))?;
    Ok((Some(keyed.input), choices))
}

fn new_backfill<'a>(
    request: &'a BackfillRequest,
    (input, choices): &'a (Option<Value>, Choices),
    by: &'a str,
) -> NewBackfill<'a> {
    NewBackfill {
        task: &request.task,
        schedule: request.schedule.as_deref(),
        input: input.as_ref(),
        from: request.from,
        to: request.to,
        continue_on_failure: request.continue_on_failure,
        only_missing: request.only_missing,
        choices,
        by,
    }
}

/// A request sent twice starts one backfill: the second is refused while the first runs.
fn already_running(BackfillRequest { task, from, to, .. }: &BackfillRequest) -> Error {
    Error::Conflict(format!("the same backfill of {task} from {from} to {to} is already running"))
}

/// Authorizes starting or planning a backfill before any input/range/choice validation runs.
///
/// Checks `request.task`, every task in `request.run_first`, and every task in
/// `request.ignore_conditions_of` (leaving out `request.leave_out`, which only skips downstream
/// tasks).
fn authorize_backfill_start(ops: &Operations, by: &Permit, request: &BackfillRequest) -> Result<Permission, Error> {
    by.require_any(Action::StartBackfill)?;
    let found = ops
        .registry
        .task(&request.task)
        .ok_or_else(|| by.missing_target(Action::StartBackfill, || no_task(&request.task)))?;
    let permission = by.allowed_on_task(&ops.registry, Action::StartBackfill, found.spec.name)?;
    for extra in request.run_first.iter().chain(&request.ignore_conditions_of) {
        by.allowed_on_task(&ops.registry, Action::StartBackfill, extra)?;
    }
    Ok(permission)
}

/// What a backfill would do on each date, or why it would be refused. It changes nothing.
pub(crate) async fn plan_backfill(ops: &Operations, by: &Permit, request: &BackfillRequest) -> Result<Plan, Error> {
    let permission = authorize_backfill_start(ops, by, request)?;
    let checked = checked(ops, request)?;
    if backfills::running_same(&ops.pool, &new_backfill(request, &checked, permission.audit_name())).await?.is_some() {
        return Err(already_running(request));
    }
    let (input, choices) = checked;
    let input = input_of(&ops.registry, input.as_ref(), request.schedule.as_deref()).map_err(Error::RuleFailed)?;
    let asked = Asked::new(Arc::clone(&ops.registry), request.task.clone(), input, choices);
    let dates = asked.dates(request.from, request.to).await?;
    let all = dates.len();
    let dates = if request.only_missing { asked.missing(&ops.pool, dates).await? } else { dates };
    let passed_over = all - dates.len();
    Ok(Plan { passed_over, ..asked.plan(&ops.pool, dates).await? })
}

impl From<NotAnswered> for Error {
    fn from(error: NotAnswered) -> Error {
        match error {
            NotAnswered::Rule(error) => Error::RuleFailed(error),
            NotAnswered::Database(error) => error.into(),
            NotAnswered::Stopping => Error::Database(sqlx::Error::PoolClosed),
        }
    }
}

/// Starts a backfill of a task over a date range. Applied, it answers the backfill's id.
pub(crate) async fn start_backfill(
    ops: &Operations,
    by: &Permit,
    mode: Mode,
    request: BackfillRequest,
) -> Result<Acted, Error> {
    let name = &request.task;
    if mode == Mode::Preview {
        let plan = plan_backfill(ops, by, &request).await?;
        let range = (request.from, request.to);
        let effects = reasons::would_backfill(name, range, &plan, request.continue_on_failure, &ops.registry.zone);
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let permission = authorize_backfill_start(ops, by, &request)?;
    let checked = checked(ops, &request)?;
    let actor = permission.audit_name();
    let backfill = new_backfill(&request, &checked, actor);
    let mut transaction = ops.pool.begin().await?;
    let id = backfills::create(&mut transaction, &backfill).await.map_err(|error| match &error {
        sqlx::Error::Database(database) if database.constraint() == Some("backfill_once") => already_running(&request),
        _ => error.into(),
    })?;
    audit::record(
        &mut transaction,
        &permission,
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
pub(crate) async fn cancel_backfill(ops: &Operations, by: &Permit, id: i64) -> Result<Done, Error> {
    by.require_any(Action::CancelBackfill)?;
    let task = backfills::task_of(&ops.pool, id).await?.ok_or_else(|| {
        by.missing_target(Action::CancelBackfill, || Error::NotFound(format!("there is no backfill {id}")))
    })?;
    let permission = by.allowed_on_task(&ops.registry, Action::CancelBackfill, &task)?;
    let actor = permission.audit_name();
    let mut transaction = ops.pool.begin().await?;
    let chain = backfills::cancel(&mut transaction, id, &reasons::cancelled(actor)).await?;
    let Some(chain) = chain else { return Err(Error::Conflict("the backfill is not running".to_owned())) };
    // A chain that pruning removed has nothing left to cancel.
    if let Some(chain) = chain
        && lock_chain(&mut transaction, chain).await?.is_some()
    {
        cancel::cancel_chain(&mut transaction, &ops.registry, chain, &reasons::cancelled_with_backfill(actor), actor)
            .await?;
    }
    audit::record(&mut transaction, &permission, Some(&task), None, None, json!({ "backfill_id": id })).await?;
    transaction.commit().await?;
    Ok(done("The backfill is cancelled.", None, Some(id)))
}
