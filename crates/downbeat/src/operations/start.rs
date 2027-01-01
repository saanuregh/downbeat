//! Starting a task, or a schedule's task now.

use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

#[cfg(feature = "console")]
use super::start_preview::StartPreview;
use super::start_preview::preview;
use super::{Acted, Error, Mode, Operations, Permission, Permit, no_schedule, no_task, refuse_off};
use crate::access::Action;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{StartRequest, Started};
use crate::schedule::{Occurrence, plan};
use crate::starting::{self, CheckedStart, StartKey};
use crate::store::idempotency::{self, Earlier};
use crate::store::{overrides, pauses};
use crate::task::KeyedInput;

/// An idempotency key and the scope it is unique in. A start with the key of an earlier one in the
/// same scope answers that start's run.
#[derive(Debug)]
struct Idempotency {
    scope: String,
    key: String,
}

impl Idempotency {
    /// `permission`'s key `key`, unique to that caller. The scope is `<name>` for `InAppClient`,
    /// `<name>/<name>` for an API key, and `console/<email>` for a person.
    fn of(permission: &Permission, key: String) -> Idempotency {
        Idempotency { scope: permission.idempotency_scope(), key }
    }
}

/// A start whose request is known to be good.
pub(super) enum Asked<'a> {
    /// An earlier start with the same key and request answers, with this run.
    Repeated {
        run_id: Uuid,
        notes: Vec<String>,
    },
    New {
        found: &'a RegisteredTask,
        checked: Box<CheckedStart>,
        notes: Vec<String>,
        now: Option<Timestamp>,
    },
}

/// Starts the task `name`, or, previewed, says what starting it would do.
pub(crate) async fn start(
    ops: &Operations,
    by: &Permit,
    mode: Mode,
    name: &str,
    request: &StartRequest,
    idempotency_key: Option<String>,
) -> Result<Acted<Started>, Error> {
    let asked = ask_start(ops, by, name, request, idempotency_key).await?;
    answer(ops, mode, asked).await
}

/// What starting the task `name` would do, as a plan.
#[cfg(feature = "console")]
pub(crate) async fn plan_start(
    ops: &Operations,
    by: &Permit,
    name: &str,
    request: &StartRequest,
    idempotency_key: Option<String>,
) -> Result<StartPreview, Error> {
    preview(ops, ask_start(ops, by, name, request, idempotency_key).await?).await
}

async fn ask_start<'a>(
    ops: &'a Operations,
    by: &Permit,
    name: &str,
    request: &StartRequest,
    idempotency_key: Option<String>,
) -> Result<Asked<'a>, Error> {
    by.require_any(Action::Start)?;
    let found = ops.registry.task(name).ok_or_else(|| by.missing_target(Action::Start, || no_task(name)))?;
    let permission = by.allowed_on_task(&ops.registry, Action::Start, found.spec.name)?;
    let idempotency = idempotency_key.map(|key| Idempotency::of(&permission, key));
    // A caller's input is decoded strictly.
    let checked = checked(permission, found, request.input.clone(), true, None, request, idempotency);
    let checked = checked.map_err(|error| off_first(found, error))?;
    if let Some(run_id) = repeated(ops, &checked).await? {
        return Ok(Asked::Repeated { run_id, notes: Vec::new() });
    }
    refuse_off(found)?;
    Ok(Asked::New { found, checked: Box::new(checked), notes: Vec::new(), now: None })
}

/// Starts schedule `name`'s task now, with the schedule's input, as an occurrence now would: its
/// `.on` rule is asked, and a date it turns off is refused with its reason, since the person can
/// start the task itself instead. A special day of its `.instead_on` rules is not off. A run is
/// for the date the schedule picks, or the occurrence's own. Dated overrides do not hold it back;
/// the preview says when today is off.
pub(crate) async fn start_schedule(
    ops: &Operations,
    by: &Permit,
    mode: Mode,
    name: &str,
    request: &StartRequest,
    idempotency_key: Option<String>,
) -> Result<Acted<Started>, Error> {
    let asked = ask_start_schedule(ops, by, mode, name, request, idempotency_key).await?;
    answer(ops, mode, asked).await
}

/// What running schedule `name` now would do, as a plan.
#[cfg(feature = "console")]
pub(crate) async fn plan_start_schedule(
    ops: &Operations,
    by: &Permit,
    name: &str,
    request: &StartRequest,
    idempotency_key: Option<String>,
) -> Result<StartPreview, Error> {
    preview(ops, ask_start_schedule(ops, by, Mode::Preview, name, request, idempotency_key).await?).await
}

async fn ask_start_schedule<'a>(
    ops: &'a Operations,
    by: &Permit,
    mode: Mode,
    name: &str,
    request: &StartRequest,
    idempotency_key: Option<String>,
) -> Result<Asked<'a>, Error> {
    by.require_any(Action::Start)?;
    let schedule =
        ops.registry.schedules.get(name).ok_or_else(|| by.missing_target(Action::Start, || no_schedule(name)))?;
    let found =
        ops.registry.task(schedule.task).ok_or_else(|| by.missing_target(Action::Start, || no_task(schedule.task)))?;
    let permission = by.allowed_on_task(&ops.registry, Action::Start, found.spec.name)?;
    if !request.input.is_null() {
        let error = Error::BadInput(format!("schedule {name} supplies the input; leave `input` out"));
        return Err(off_first(found, error));
    }
    let idempotency = idempotency_key.map(|key| Idempotency::of(&permission, key));
    let input = schedule.input.clone();
    let mut notes = vec![format!("Would take the input {input} from schedule {name}.")];
    // A schedule's input is read as firing reads it.
    let checked = checked(permission, found, input.clone(), false, Some(name), request, idempotency);
    let checked = checked.map_err(|error| off_first(found, error))?;
    if let Some(run_id) = repeated(ops, &checked).await? {
        return Ok(Asked::Repeated { run_id, notes });
    }
    refuse_off(found)?;
    let now = crate::store::database_now(&ops.pool).await?;
    let occurrence = Occurrence::at_instant(now, &schedule.zone);
    let chosen = match plan::ask_date(schedule, found, occurrence.date()).map_err(Error::RuleFailed)? {
        Ok(for_date) => for_date,
        Err(reason) => {
            return Err(Error::Conflict(reasons::run_now_skipped(name, &reason, found.spec.name)));
        }
    };
    // Run now is for the date the schedule would give an occurrence now, unless the request names
    // one. On a date the task does not have, it is for the task's latest date, as any start is.
    let for_date = match request.for_date {
        Some(date) => date,
        None if found.has_date(chosen, Some(&input)).map_err(Error::RuleFailed)? => chosen,
        None => {
            let latest = ops.registry.default_date(found, Some(&input), now).map_err(Error::RuleFailed)?;
            let rule = found.spec.dates.as_ref().map_or("its dates rule", |rule| rule.name);
            notes.push(format!("{}; the run is for {latest}, its latest.", reasons::not_one_of(chosen, rule)));
            latest
        }
    };
    if mode == Mode::Preview {
        let names = [name];
        let (paused, overrides) = tokio::try_join!(
            pauses::schedule_paused(&ops.pool, name),
            overrides::in_range(&ops.pool, &names, occurrence.date(), occurrence.date()),
        )?;
        if paused {
            notes.push("This schedule is paused; running it now does not resume it.".to_owned());
        }
        if let Some(row) = overrides.iter().find(|row| row.date == occurrence.date() && row.schedule == name) {
            notes.push(format!("Today is off for this schedule: {}; it would run anyway.", row.note));
        }
    }
    let checked = Box::new(CheckedStart { for_date: Some(for_date), ..checked });
    Ok(Asked::New { found, checked, notes, now: Some(now) })
}

/// The start `request` asks for, once its input, options and key are known to be good, for the date the
/// request names. `schedule` supplied the input, for a schedule run now.
fn checked(
    permission: Permission,
    found: &RegisteredTask,
    input: Value,
    strict: bool,
    schedule: Option<&str>,
    request: &StartRequest,
    idempotency: Option<Idempotency>,
) -> Result<CheckedStart, Error> {
    let name = found.spec.name;
    let KeyedInput { input, hash: input_hash, turn_value } = found
        .spec
        .keyed(input, strict)
        .map_err(|error| Error::BadInput(format!("the input does not match {name}'s input type: {error}")))?;
    starting::refuse_dry_run(found, request.dry_run).map_err(Error::BadInput)?;
    if let Some(Idempotency { scope, key }) = &idempotency {
        starting::check_key(scope, key)?;
    }
    // A schedule run now keys on its schedule too, so one key cannot cross a task's schedules. The
    // date compared is the one the request named, so a retry the next day is still the same request.
    let idempotency = idempotency.map(|Idempotency { scope, key }| StartKey {
        scope,
        key: match schedule {
            Some(schedule) => format!("schedule {schedule}: {key}"),
            None => key,
        },
        for_date: request.for_date,
    });
    Ok(CheckedStart {
        task: name.to_owned(),
        input,
        input_hash,
        turn_value,
        options: starting::options_of(request),
        permission,
        idempotency,
        schedule: schedule.map(str::to_owned),
        for_date: request.for_date,
    })
}

/// That a task is off, when it is, rather than what else is wrong with a start of it.
fn off_first(found: &RegisteredTask, error: Error) -> Error {
    refuse_off(found).err().unwrap_or(error)
}

/// The run of the earlier start whose key a start uses. Asked before anything that may have changed since
/// can refuse the start, such as the task being switched off or a rule about today, so a request sent again
/// always learns its run. `None` when the start has no key, or a new one.
async fn repeated(ops: &Operations, checked: &CheckedStart) -> Result<Option<Uuid>, Error> {
    let Some(keyed) = checked.keyed() else { return Ok(None) };
    match idempotency::earlier(&ops.pool, &keyed).await? {
        Some(Earlier::Same(run_id)) => Ok(Some(run_id)),
        Some(Earlier::Different) => Err(Error::KeyUsed),
        None => Ok(None),
    }
}

async fn answer(ops: &Operations, mode: Mode, asked: Asked<'_>) -> Result<Acted<Started>, Error> {
    if mode == Mode::Preview {
        return Ok(Acted::Previewed(preview(ops, asked).await?.into()));
    }
    Ok(Acted::Done(match asked {
        Asked::Repeated { run_id, .. } => Started::Repeated(run_id),
        Asked::New { checked, .. } => starting::start(&ops.pool, &ops.registry, *checked).await?,
    }))
}
