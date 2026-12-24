//! Starting a task, or a schedule's task now, and what its own date rules would do to a run, which a
//! start's preview and a retry's preview both report.

use crate::rpc::types::{StartRequest, Started};
use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use super::{Acted, Actor, Error, Mode, Operations, known_schedule, refuse_off, task};
use crate::conditions::History as _;
use crate::dates::{LatestStart, SetBy};
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{Occurrence, plan};
use crate::starting::{self, CheckedStart, StartKey};
use crate::store::idempotency::{self, Earlier};
use crate::store::{overrides, pauses, runs};
use crate::task::{KeyedInput, Turn};
use crate::worker::StoreHistory;
use crate::{conditions, evaluate, task_waits};

/// An idempotency key and the scope it is unique in. A start with the key of an earlier one in the
/// same scope answers that start's run.
#[derive(Debug)]
pub(crate) struct Idempotency {
    pub(crate) scope: String,
    pub(crate) key: String,
}

impl Idempotency {
    /// `actor`'s key `key`, unique to that actor. The scope is `<name>/<name>` for an API key
    /// and `console/<email>` for a person.
    pub(crate) fn of(actor: &Actor, key: String) -> Idempotency {
        let scope = match actor {
            Actor::Client { name } => format!("{name}/{name}"),
            #[cfg(feature = "console")]
            Actor::Person { email } => format!("console/{email}"),
        };
        Idempotency { scope, key }
    }
}

/// Starts the task `name`, or, previewed, says what starting it would do.
pub(crate) async fn start(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    name: &str,
    request: &StartRequest,
    idempotency: Option<Idempotency>,
) -> Result<Acted<Started>, Error> {
    let found = task(&ops.registry, name)?;
    // A caller's input is decoded strictly.
    let checked = checked(actor, found, request.input.clone(), true, None, request, idempotency);
    let checked = checked.map_err(|error| off_first(found, error))?;
    if let Some(repeated) = repeated(ops, mode, &checked, &[]).await? {
        return Ok(repeated);
    }
    refuse_off(found)?;
    start_checked(ops, mode, found, checked, Vec::new(), None).await
}

/// Starts schedule `name`'s task now, with the schedule's input, as an occurrence now would: its
/// `.on` rule is asked, and a date it turns off is refused with its reason, since the person can
/// start the task itself instead. A special day of its `.instead_on` rules is not off. A run is
/// for the date the schedule picks, or the occurrence's own. Dated overrides do not hold it back;
/// the preview says when today is off.
pub(crate) async fn start_schedule(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    name: &str,
    request: &StartRequest,
    idempotency: Option<Idempotency>,
) -> Result<Acted<Started>, Error> {
    let schedule = known_schedule(&ops.registry, name)?;
    let found = task(&ops.registry, schedule.task)?;
    if !request.input.is_null() {
        let error = Error::BadInput(format!("schedule {name} supplies the input; leave `input` out"));
        return Err(off_first(found, error));
    }
    let input = schedule.input.clone();
    let mut effects = vec![format!("Would take the input {input} from schedule {name}.")];
    // A schedule's input is read as firing reads it.
    let checked = checked(actor, found, input.clone(), false, Some(name), request, idempotency);
    let checked = checked.map_err(|error| off_first(found, error))?;
    if let Some(repeated) = repeated(ops, mode, &checked, &effects).await? {
        return Ok(repeated);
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
            effects.push(format!("{}; the run is for {latest}, its latest.", reasons::not_one_of(chosen, rule)));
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
            effects.push("This schedule is paused; running it now does not resume it.".to_owned());
        }
        if let Some(row) = overrides.iter().find(|row| row.date == occurrence.date() && row.schedule == name) {
            effects.push(format!("Today is off for this schedule: {}; it would run anyway.", row.note));
        }
    }
    start_checked(ops, mode, found, CheckedStart { for_date: Some(for_date), ..checked }, effects, Some(now)).await
}

/// The start `request` asks for, once its input, options and key are known to be good, for the date the
/// request names. `schedule` supplied the input, for a schedule run now.
fn checked(
    actor: &Actor,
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
        started_by: actor.started_by(),
        actor: Some(actor.audit_name().to_owned()),
        idempotency,
        schedule: schedule.map(str::to_owned),
        for_date: request.for_date,
    })
}

/// That a task is off, when it is, rather than what else is wrong with a start of it.
fn off_first(found: &RegisteredTask, error: Error) -> Error {
    refuse_off(found).err().unwrap_or(error)
}

/// The answer to a start whose key an earlier start used: that start's run, or, previewed, that it would
/// be, after `effects`. Asked before anything that may have changed since can refuse the start, such as
/// the task being switched off or a rule about today, so a request sent again always learns its run.
/// `None` when the start has no key, or a new one.
async fn repeated(
    ops: &Operations,
    mode: Mode,
    checked: &CheckedStart,
    effects: &[String],
) -> Result<Option<Acted<Started>>, Error> {
    let Some(keyed) = checked.keyed() else { return Ok(None) };
    match idempotency::earlier(&ops.pool, &keyed).await? {
        Some(Earlier::Same(run_id)) if mode == Mode::Preview => {
            let effects = [effects, &[repeated_effect(run_id)]].concat();
            Ok(Some(Acted::preview(effects, Vec::new())))
        }
        Some(Earlier::Same(run_id)) => Ok(Some(Acted::Done(Started::Repeated(run_id)))),
        Some(Earlier::Different) => Err(starting::key_used_for_another_request()),
        None => Ok(None),
    }
}

/// Starts what [`checked`] checked, or, previewed, says what that would do, after `effects`.
async fn start_checked(
    ops: &Operations,
    mode: Mode,
    found: &RegisteredTask,
    request: CheckedStart,
    mut effects: Vec<String>,
    now: Option<Timestamp>,
) -> Result<Acted<Started>, Error> {
    if mode == Mode::Preview {
        let registry = &ops.registry;
        let now = match now {
            Some(now) => now,
            None => crate::store::database_now(&ops.pool).await?,
        };
        let date =
            registry.start_date(found, request.for_date, Some(&request.input), now).map_err(Error::RuleFailed)?;
        // The run is prepared once it is due.
        let due = request.options.wait_until.map_or(now, |at| at.max(now));
        let ignore = request.options.ignore_conditions;
        let timeout = starting::timeout_of(&request.options);
        effects.extend(date_effects(registry, found, Some(&request.input), date, ignore, timeout, due)?);
        if !ignore {
            for reason in unmet_skip_conditions(ops, found, &request, date).await? {
                effects.push(format!("Would be skipped: {reason}."));
            }
            effects.extend(would_wait(ops, found, &request.input, date, timeout).await?);
        }
        return preview_start(ops, found, &request, date, effects).await;
    }
    let started = starting::start(&ops.pool, &ops.registry, request).await?;
    Ok(Acted::Done(started))
}

/// What a run for `date` would wait for, from the helper its look decides by
/// ([`task_waits::unmet`]), with the latest start that ends the wait; `None` when every wait holds.
async fn would_wait(
    ops: &Operations,
    found: &RegisteredTask,
    input: &Value,
    date: Date,
    timeout: Option<runs::Timeout>,
) -> Result<Option<String>, Error> {
    let registry = &ops.registry;
    let unmet = task_waits::unmet(registry, found, date, &StoreHistory(&ops.pool)).await?.map_err(Error::RuleFailed)?;
    if unmet.is_empty() {
        return Ok(None);
    }
    let window = found.window(date, Some(input), &registry.zone).map_err(Error::RuleFailed)?;
    let latest = window.latest_start(registry.longest_call(found, timeout));
    Ok(Some(reasons::would_wait_for_tasks(&unmet, date, latest.as_ref(), &registry.zone)))
}

/// What a preview says when an earlier start with the same key and request answers instead.
fn repeated_effect(run_id: uuid::Uuid) -> String {
    format!(
        "Would answer with run {}, which an earlier start with this key created; nothing new would start.",
        reasons::short(run_id)
    )
}

/// `for_date` is the run's date, from `Registry::start_date`.
async fn preview_start(
    ops: &Operations,
    found: &RegisteredTask,
    request: &CheckedStart,
    for_date: Date,
    mut effects: Vec<String>,
) -> Result<Acted<Started>, Error> {
    let options = &request.options;
    let name = found.spec.name;
    let queued = runs::queued_for_same_work(&ops.pool, name, for_date, &request.input_hash).await?;
    let begun = if starting::start_wakes_waiting_work(options, &found.spec.limits) {
        let turn_key =
            starting::turn_key(name, &found.spec.limits, for_date, &request.input_hash, request.turn_value.as_deref());
        runs::begun_for_same_work(&ops.pool, name, for_date, &request.input_hash, &turn_key).await?
    } else {
        None
    };
    let dry = if options.dry_run { " as a dry run" } else { "" };
    effects.push(format!("Would run {name} for {for_date}{dry}."));
    let joins_queued_work = !starting::deliberate(options);
    match (begun, queued) {
        (Some(run_id), _) => {
            effects.push(format!("Would join run {}, which has begun the same work.", reasons::short(run_id)));
        }
        (None, Some(run_id)) if joins_queued_work => {
            effects
                .push(format!("Would join run {}, which is already queued for the same work.", reasons::short(run_id)));
        }
        _ => effects.push(format!("Would create a run of {name} on queue {}.", found.spec.limits.queue)),
    }
    if conditions::waits_for_next_scheduled_time(
        &ops.registry,
        found,
        joins_queued_work,
        options.dry_run,
        Some(&request.input_hash),
    ) {
        effects.push("If it is not ready, it waits for the task's next scheduled time.".to_owned());
    }
    let children: Vec<&str> =
        ops.registry.children_created(name, options.dry_run).map(|child| child.spec.name).collect();
    if options.without_children || children.is_empty() {
        effects.push("Nothing would follow it.".to_owned());
    } else {
        effects.push(format!("When it ends, it can start: {}.", children.join(", ")));
    }
    let false_conditions =
        if options.ignore_conditions { false_conditions(ops, found, request, for_date).await? } else { Vec::new() };
    Ok(Acted::preview(effects, false_conditions))
}

/// Conditions that would skip a run right now (`accepts`, `latest_date_only`, and `needs`). Used
/// both for plain preview `effects` and as the skip half of `false_conditions` under
/// `ignore_conditions`. Unlike preparing a run, every condition is evaluated, and one that panics
/// or errs counts as false.
async fn unmet_skip_conditions(
    ops: &Operations,
    found: &RegisteredTask,
    request: &CheckedStart,
    for_date: Date,
) -> Result<Vec<String>, Error> {
    let mut unmet = Vec::new();
    if let Some(rule) = &found.spec.accepts
        && !evaluate::accepts(found, &request.input).unwrap_or(false)
    {
        unmet.push(format!("{} does not accept this input", rule.name));
    }
    let history = StoreHistory(&ops.pool);
    if found.spec.latest_date_only {
        let turn = starting::turn_key(
            found.spec.name,
            &found.spec.limits,
            for_date,
            &request.input_hash,
            request.turn_value.as_deref(),
        );
        let same = match found.spec.limits.turn {
            Turn::OneAtATimePer(_) => conditions::SameInput::Turn(&turn),
            Turn::SameWork => conditions::SameInput::Hash(&request.input_hash),
        };
        if let Some(newer) = history.newest_success_after(found.spec.name, for_date, same).await? {
            unmet.push(format!("only the latest date runs; {for_date} is older than {newer}"));
        }
    }
    for need in &found.needs {
        let met = conditions::fact_holds(&ops.registry, need, for_date, &history).await?;
        if !met.map_err(Error::RuleFailed)? {
            unmet.push(format!("needs {}", need.task));
        }
    }
    Ok(unmet)
}

/// The conditions of a task that are false right now, for a start that would ignore them. Unlike
/// preparing a run, every condition is evaluated, and one that panics or errs counts as false.
async fn false_conditions(
    ops: &Operations,
    found: &RegisteredTask,
    request: &CheckedStart,
    for_date: Date,
) -> Result<Vec<String>, Error> {
    let mut false_now = unmet_skip_conditions(ops, found, request, for_date).await?;
    let history = StoreHistory(&ops.pool);
    let unmet = task_waits::unmet(&ops.registry, found, for_date, &history).await?;
    false_now.extend(unmet.map_err(Error::RuleFailed)?.into_iter().map(|task| format!("waits for {task}")));
    // A link's `.when_changed()` is not listed: it applies only to runs that link starts.
    Ok(false_now)
}

/// What the task's `dates` rule and window would do to a run for `date` due at `at`, as preparing it
/// would decide: skip a date the rule is false for, expire immediately when already past its latest
/// start (matching `Window::call_at`), else wait for a `not_before` that has not come and note if
/// it would expire before that `not_before` arrives.
pub(crate) fn date_effects(
    registry: &Registry,
    found: &RegisteredTask,
    input: Option<&Value>,
    date: Date,
    ignore_conditions: bool,
    timeout: Option<runs::Timeout>,
    at: Timestamp,
) -> Result<Vec<String>, Error> {
    let anyway = "it would run anyway, as conditions are ignored";
    if let Some(rule) = found.date_off_by(date, input).map_err(Error::RuleFailed)? {
        let off = reasons::not_one_of(date, rule);
        return Ok(vec![if ignore_conditions {
            format!("{off}; {anyway}.")
        } else {
            format!("{off}; the run would be skipped.")
        }]);
    }
    let window = found.window(date, input, &registry.zone).map_err(Error::RuleFailed)?;
    let window = window.with_start_within(at, found.spec.limits.start_within);
    let latest = window.latest_start(registry.longest_call(found, timeout));
    let mut effects = Vec::new();
    if ignore_conditions {
        if let Some(not_before) = window.not_before
            && not_before.at > at
        {
            let (until, function) = (reasons::local_time(not_before.at, &registry.zone), not_before.function);
            effects.push(format!("{date}'s run may not start before {until} ({function}); {anyway}."));
        }
        if let Some(latest) = latest
            && at > latest.at
        {
            let basis = reasons::latest_start_basis(&latest, &registry.zone);
            let latest = reasons::latest_start_time(&latest, &registry.zone);
            effects.push(format!("{date}'s latest start was {latest} ({basis}); {anyway}."));
        }
        return Ok(effects);
    }
    // Check latest start before `not_before`, matching `Window::call_at`: a run already past its
    // latest start expires at once without waiting for `not_before`.
    if let Some(latest) = latest
        && at > latest.at
    {
        let basis = reasons::latest_start_basis(&latest, &registry.zone);
        let latest = reasons::latest_start_time(&latest, &registry.zone);
        effects.push(format!("Would end as expired: its latest start was {latest} ({basis})."));
        return Ok(effects);
    }
    if let Some(not_before) = window.not_before
        && not_before.at > at
    {
        let (until, function) = (reasons::local_time(not_before.at, &registry.zone), not_before.function);
        effects.push(format!("{date}'s run may not start yet; it would wait until {until} ({function})."));
        // Even on a tie where `StartBy`/`FinishBy` wins `Window::latest_start`, `start_within`
        // still expires the parked run at `not_before == at + start_within` because `store::claim`
        // requires `expires_at > now()`.
        let expired_by = latest
            .filter(|latest| match latest.set_by {
                SetBy::StartWithin(_) => not_before.at >= latest.at,
                SetBy::StartBy(_) | SetBy::FinishBy { .. } => not_before.at > latest.at,
            })
            .or_else(|| {
                let sw = window.start_within?;
                let expires_at = crate::time::plus(sw.from, sw.within);
                (not_before.at >= expires_at).then_some(LatestStart { at: expires_at, set_by: SetBy::StartWithin(sw) })
            });
        if let Some(latest) = expired_by {
            let basis = reasons::latest_start_basis(&latest, &registry.zone);
            let latest = reasons::latest_start_time(&latest, &registry.zone);
            effects.push(format!("Would end as expired: its latest start was {latest} ({basis})."));
        }
    }
    Ok(effects)
}
