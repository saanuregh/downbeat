//! Backfills: a dated task run for each of its dates in a range. The list, previewing, starting and
//! cancelling one.

use std::sync::Arc;

use jiff::civil::Date;

use crate::rpc::types::{AuditAction, BackfillRequest, BackfillView, Done, Page, PageRequest};
use serde_json::{Value, json};

use super::{Acted, Actor, Error, Mode, Operations, done, id_cursor, page_of, page_size, task};
use crate::backfill::choices::Choices;
use crate::backfill::input_of;
use crate::backfill::plan::{DATES_LOOKED_AT, Facts, Plan, Route, Wanted, plan};
use crate::conditions::SameInput;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::store::backfills::{self, BackfillRow, NewBackfill};
use crate::store::ending::lock_chain;
use crate::store::{audit, cancel, history};
use crate::task::Turn;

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
        choices,
        by,
    }
}

/// A request sent twice starts one backfill: the second is refused while the first runs.
fn already_running(BackfillRequest { task, from, to, .. }: &BackfillRequest) -> Error {
    Error::Conflict(format!("the same backfill of {task} from {from} to {to} is already running"))
}

/// What a backfill would do on each date, or why it would be refused. It changes nothing.
pub(crate) async fn plan_backfill(ops: &Operations, actor: &Actor, request: &BackfillRequest) -> Result<Plan, Error> {
    let checked = checked(ops, request)?;
    if backfills::running_same(&ops.pool, &new_backfill(request, &checked, actor.audit_name())).await?.is_some() {
        return Err(already_running(request));
    }
    let (input, choices) = checked;
    let input = input_of(&ops.registry, input.as_ref(), request.schedule.as_deref()).map_err(Error::RuleFailed)?;
    let asked = Arc::new(Asked { task: request.task.clone(), input, choices });
    let (from, to, asking) = (request.from, request.to, Arc::clone(&asked));
    let (dates, wanted) = asking_rules(ops, move |registry| {
        let task = asking.task(registry)?;
        let mut dates = Vec::new();
        for date in crate::dates::days_through(from, to) {
            if task.has_date(date, Some(&asking.input))? {
                dates.push(date);
            }
        }
        Ok((dates, Wanted::of(&asking.route(registry)?)?))
    })
    .await?;
    let facts = read_facts(ops, &wanted, &dates[..dates.len().min(DATES_LOOKED_AT)]).await?;
    let now = crate::store::database_now(&ops.pool).await?;
    asking_rules(ops, move |registry| plan(registry, &asked.route(registry)?, &dates, &facts, now)).await
}

/// The backfill a plan is made for.
struct Asked {
    task: String,
    input: Value,
    choices: Choices,
}

impl Asked {
    fn task<'a>(&self, registry: &'a Registry) -> Result<&'a RegisteredTask, String> {
        registry.task(&self.task).ok_or_else(|| format!("task {} is not in this build", self.task))
    }

    fn route<'a>(&'a self, registry: &'a Registry) -> Result<Route<'a>, String> {
        Ok(Route::of(registry, self.task(registry)?, self.input.clone(), &self.choices))
    }
}

/// Calls the product's rules many times, on a thread that may block.
async fn asking_rules<T: Send + 'static>(
    ops: &Operations,
    ask: impl FnOnce(&Registry) -> Result<T, String> + Send + 'static,
) -> Result<T, Error> {
    let registry = Arc::clone(&ops.registry);
    match tokio::task::spawn_blocking(move || ask(&registry)).await {
        Ok(answer) => answer.map_err(Error::RuleFailed),
        Err(join) => Err(Error::RuleFailed(join.to_string())),
    }
}

async fn read_facts(ops: &Operations, wanted: &Wanted, dates: &[Date]) -> Result<Facts, Error> {
    let mut facts = Facts::default();
    let Some(&first) = dates.first() else { return Ok(facts) };
    if !wanted.on_dates.is_empty() {
        for (task, date, done) in history::stands_on_dates(&ops.pool, &wanted.on_dates, dates).await? {
            if let Some(&task) = wanted.on_dates.iter().find(|name| **name == task) {
                if done {
                    facts.done.insert((task, date))
                } else {
                    facts.under_way.insert((task, date))
                };
            }
        }
    }
    for &(task, within) in &wanted.within {
        if history::succeeded_within(&ops.pool, task, within).await? {
            facts.within.insert((task, within));
        }
    }
    for (task, same) in &wanted.newest {
        let by_turn =
            ops.registry.task(task).is_some_and(|task| matches!(task.spec.limits.turn, Turn::OneAtATimePer(_)));
        let input = if by_turn { SameInput::Turn(same) } else { SameInput::Hash(same) };
        if let Some(newest) = history::newest_success_after(&ops.pool, task, first, input).await? {
            facts.newest.insert((*task, same.clone()), newest);
        }
    }
    Ok(facts)
}

/// Starts a backfill of a task over a date range. Applied, it answers the backfill's id.
pub(crate) async fn start_backfill(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    request: BackfillRequest,
) -> Result<Acted, Error> {
    let name = &request.task;
    if mode == Mode::Preview {
        let plan = plan_backfill(ops, actor, &request).await?;
        let range = (request.from, request.to);
        let effects = reasons::would_backfill(name, range, &plan, request.continue_on_failure);
        return Ok(Acted::preview(effects, Vec::new()));
    }
    let checked = checked(ops, &request)?;
    let by = actor.audit_name();
    let backfill = new_backfill(&request, &checked, by);
    let mut transaction = ops.pool.begin().await?;
    let id = backfills::create(&mut transaction, &backfill).await.map_err(|error| match &error {
        sqlx::Error::Database(database) if database.constraint() == Some("backfill_once") => already_running(&request),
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
