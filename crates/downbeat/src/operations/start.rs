//! Starting a job, or a schedule's job now, and what its own date rules would do to a run, which a
//! start's preview and a retry's preview both report.

use crate::rpc::types::{StartRequest, Started};
use chrono::NaiveDate;
use serde_json::Value;

use super::{Acted, Actor, Error, Mode, Operations, job, known_schedule, refuse_absent};
use crate::evaluate;
use crate::job::KeyedInput;
use crate::pipeline::NeedTest;
use crate::reasons;
use crate::registry::{RegisteredJob, Registry};
use crate::schedule::plan::{PlanSource, ScheduleOverride};
use crate::schedule::{DayPlan, Occurrence, plan};
use crate::start_options::StartOptions;
use crate::starting::{self, CheckedStart};
use crate::store::{history, overrides, pauses, runs};
use crate::{DatabaseError, Error as StartError};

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
            Actor::Person { email } => format!("console/{email}"),
        };
        Idempotency { scope, key }
    }
}

/// Starts the job `name`, or, previewed, says what starting it would do.
pub(crate) async fn start(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    name: &str,
    request: &StartRequest,
    idempotency: Option<Idempotency>,
) -> Result<Acted<Started>, Error> {
    let found = job(&ops.registry, name)?;
    refuse_absent(&ops.registry, found)?;
    refuse_date_of_undated(found, request)?;
    let asked = Asked {
        job: found,
        input: request.input.clone(),
        strict: true,
        schedule: None,
        for_date: request.for_date,
        effects: Vec::new(),
    };
    start_asked(ops, actor, mode, asked, request, idempotency).await
}

/// Starts schedule `name`'s job now, with the input the schedule gives an occurrence now. The day
/// rule and dated overrides do not hold it back; the preview says when today is off.
pub(crate) async fn start_schedule(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    name: &str,
    request: &StartRequest,
    idempotency: Option<Idempotency>,
) -> Result<Acted<Started>, Error> {
    let schedule = known_schedule(&ops.registry, name)?;
    if !request.input.is_null() {
        return Err(Error::BadInput(format!("schedule {name} supplies the input; leave `input` out")));
    }
    let found = job(&ops.registry, schedule.job)?;
    refuse_date_of_undated(found, request)?;
    let now = crate::store::database_now(&ops.pool).await?;
    let occurrence = Occurrence::at_instant(now, schedule.zone);
    let input = schedule.input_for(&occurrence).map_err(Error::BadInput)?;
    // Run now is for the date the schedule would give an occurrence now, unless the request names
    // one. On a date the job does not have, it is for the job's latest date, as any start is.
    let mut effects = vec![format!("Would take the input {input} from schedule {name}.")];
    let for_date = match request.for_date {
        Some(date) => Some(date),
        None => match ops.registry.occurrence_date(found, schedule, &occurrence).await.map_err(Error::RuleFailed)? {
            Some(date) if !ops.registry.has_date(found, date, Some(&input)).await.map_err(Error::RuleFailed)? => {
                let latest = ops.registry.default_date(found, Some(&input), now).await.map_err(Error::RuleFailed)?;
                effects.push(format!(
                    "{date} is not one of {}'s dates; the run is for {latest}, its latest.",
                    found.spec.name
                ));
                Some(latest)
            }
            date => date,
        },
    };
    if mode == Mode::Preview {
        if pauses::schedule_paused(&ops.pool, name).await? {
            effects.push("This schedule is paused; running it now does not resume it.".to_owned());
        }
        let overrides =
            overrides::of_schedule(&ops.pool, name).await?.into_iter().map(ScheduleOverride::from).collect::<Vec<_>>();
        match plan::plan_for(&ops.registry, schedule, &overrides, occurrence.date()).await {
            // A date the job's own `dates` rule turns off is the job's to say, below. A schedule for
            // the date before is off only by `.only_after_job_dates()`, and its run would still run.
            Ok((DayPlan::Off(_), PlanSource::JobDates(_))) if !schedule.for_previous_date => {}
            Ok((DayPlan::Off(reason), _)) => {
                effects.push(format!("Today is off for this schedule: {reason}; it would run anyway."));
            }
            Ok(_) => {}
            Err(error) => effects.push(format!("Today's plan for this schedule could not be read: {error}.")),
        }
    }
    let asked = Asked { job: found, input, strict: false, schedule: Some(name.to_owned()), for_date, effects };
    start_asked(ops, actor, mode, asked, request, idempotency).await
}

/// A request field is never silently dropped: an undated job's run has no date, so a start that
/// names one is refused. `run.start` still ignores it, since a dated run's children may be undated.
fn refuse_date_of_undated(found: &RegisteredJob, request: &StartRequest) -> Result<(), Error> {
    if request.for_date.is_some() && !found.spec.dated {
        return Err(Error::BadRequest(format!(
            "{} is not dated, so it takes no `for_date`; leave it out",
            found.spec.name
        )));
    }
    Ok(())
}

/// A start once its job and input are known.
struct Asked<'a> {
    job: &'a RegisteredJob,
    input: Value,
    /// Whether the input is decoded strictly, as a caller's is; a schedule's is read as firing
    /// reads it.
    strict: bool,
    /// The schedule that supplied the input, for a schedule run now.
    schedule: Option<String>,
    /// The date asked for, by the request or a schedule run now.
    for_date: Option<NaiveDate>,
    /// What a preview says before the start's own effects.
    effects: Vec<String>,
}

async fn start_asked(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    asked: Asked<'_>,
    request: &StartRequest,
    idempotency: Option<Idempotency>,
) -> Result<Acted<Started>, Error> {
    let Asked { job: found, input, strict, schedule, for_date, mut effects } = asked;
    let name = found.spec.name;
    let KeyedInput { input, hash: input_hash, turn_value } = found
        .spec
        .input_ops
        .keyed(name, input, strict)
        .map_err(|error| Error::BadInput(format!("the input does not match {name}'s input type: {error}")))?;
    starting::refuse_dry_run(found, request.dry_run).map_err(|error| Error::BadInput(error.to_string()))?;
    let options = StartOptions::from_request(request);
    if mode == Mode::Preview {
        let registry = &ops.registry;
        let now = chrono::Utc::now();
        let date = registry.start_date(found, for_date, Some(&input), now).await.map_err(Error::RuleFailed)?;
        // The run is prepared once it is due, and an undated run's date is the date it is due.
        let due = options.not_before.map_or(now, |at| at.max(now));
        let rules_date = registry.date_of_run(date, due, schedule.as_deref());
        let ignore = options.ignore_conditions;
        effects.extend(date_effects(registry, found, Some(&input), rules_date, ignore, due).await?);
        return preview_start(ops, found, &input, &input_hash, &options, date, effects).await;
    }
    let request = CheckedStart {
        job: name.to_owned(),
        input,
        input_hash,
        turn_value,
        options,
        started_by: actor.started_by(),
        actor: Some(actor.audit_name().to_owned()),
        // A schedule run now keys on its schedule too, so one key cannot cross a job's schedules.
        idempotency: idempotency.map(|Idempotency { scope, key }| {
            let key = match &schedule {
                Some(schedule) => format!("schedule {schedule}: {key}"),
                None => key,
            };
            (scope, key)
        }),
        schedule,
        for_date,
    };
    let started = starting::start(&ops.pool, &ops.registry, request).await.map_err(|error| match error {
        StartError::Database(DatabaseError(error)) => Error::Database(error),
        dates @ StartError::Dates { .. } => Error::RuleFailed(dates.to_string()),
        absent @ (StartError::NotInEnvironment { .. } | StartError::NoEnvironment { .. }) => {
            Error::Conflict(absent.to_string())
        }
        other => Error::BadInput(other.to_string()),
    })?;
    Ok(Acted::Done(started))
}

/// `for_date` is the run's date, from `Registry::start_date`.
async fn preview_start(
    ops: &Operations,
    found: &RegisteredJob,
    input: &Value,
    input_hash: &str,
    options: &StartOptions,
    for_date: Option<NaiveDate>,
    mut effects: Vec<String>,
) -> Result<Acted<Started>, Error> {
    let name = found.spec.name;
    let queued = runs::queued_for_same_work(&ops.pool, name, for_date, input_hash).await?;
    if let Some(date) = for_date {
        effects.push(format!("Would run {name} for {date}."));
    }
    match queued {
        Some(run_id) if !options.deliberate() => {
            effects
                .push(format!("Would join run {}, which is already queued for the same work.", reasons::short(run_id)));
        }
        _ => effects.push(format!("Would create a run of {name} on queue {}.", found.spec.policy.queue)),
    }
    let mut children = ops.registry.children.get(name).cloned().unwrap_or_default();
    children.retain(|child| ops.registry.job(child).is_some_and(|child| child.present_here));
    if options.without_children || children.is_empty() {
        effects.push("Nothing would follow it.".to_owned());
    } else {
        effects.push(format!("When it ends, it can start: {}.", children.join(", ")));
    }
    let false_conditions =
        if options.ignore_conditions { false_conditions(ops, found, input, for_date).await? } else { Vec::new() };
    Ok(Acted::preview(effects, false_conditions))
}

/// The conditions of a job that are false right now, for a start that would ignore them. Unlike
/// preparing a run, every condition is evaluated, and one that panics or errs counts as false.
async fn false_conditions(
    ops: &Operations,
    found: &RegisteredJob,
    input: &Value,
    for_date: Option<NaiveDate>,
) -> Result<Vec<String>, Error> {
    let mut false_now = Vec::new();
    for condition in &found.conditions {
        if !evaluate::holds(found, condition, input).unwrap_or(false) {
            false_now.push(format!("only if '{}'", condition.name));
        }
    }
    for need in &found.needs {
        let met = match (&need.test, evaluate::need_hash(need, input)) {
            (NeedTest::DoneWithin(within), _) => history::succeeded_within(&ops.pool, need.job, *within).await?,
            (NeedTest::DoneFor(_), Ok(Some(hash))) => history::succeeded_for(&ops.pool, need.job, &hash).await?,
            (NeedTest::DoneFor(_), _) => false,
            (NeedTest::DoneOnSameDate, _) => match for_date {
                Some(date) => {
                    ops.registry.needed_date_off(need.job, date).await.map_err(Error::RuleFailed)?
                        || history::succeeded_on_date(&ops.pool, need.job, date).await?
                }
                None => false,
            },
        };
        if !met {
            false_now.push(format!("needs {}", need.job));
        }
    }
    // `if_changed` is not listed: it applies only to runs a schedule or a link starts.
    Ok(false_now)
}

/// What the job's own rules about the date would do to a run for `date` prepared at `at`, as
/// preparing it would decide: skip a date its `dates` rule turns off, wait for a date its
/// `not_before` rule says is not ready, and expire a run whose latest start, by its `not_after`
/// rule, has passed by the time it may start. `date` is the date the rules look at, from
/// `Registry::date_of_run`; an `input` of `None` is not known yet.
pub(crate) async fn date_effects(
    registry: &Registry,
    found: &RegisteredJob,
    input: Option<&Value>,
    date: NaiveDate,
    ignore_conditions: bool,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<String>, Error> {
    if found.dates.is_none() && found.spec.not_before.is_none() && found.spec.not_after.is_none() {
        return Ok(Vec::new());
    }
    let name = found.spec.name;
    let anyway = "it would run anyway, as conditions are ignored";
    if let Some(reason) = registry.date_off(found, date, input).await.map_err(Error::RuleFailed)? {
        return Ok(vec![if ignore_conditions {
            format!("{date} is not one of {name}'s dates; {anyway}.")
        } else {
            format!("{date} is not one of {name}'s dates; the run would be skipped ({reason}).")
        }]);
    }
    let mut effects = Vec::new();
    let mut starts_at = at;
    if let Some(ready) = registry.not_before_at(found, date, input).await.map_err(Error::RuleFailed)?
        && ready > at
    {
        let rule = found.spec.not_before.as_ref().map_or("", |rule| rule.name.as_str());
        let until = reasons::local_time(ready, registry.zone);
        effects.push(if ignore_conditions {
            format!("{date}'s run may not start before {until} ({rule}); {anyway}.")
        } else {
            starts_at = ready;
            format!("{date}'s run may not start yet; it would wait until {until} ({rule}).")
        });
    }
    if let Some(latest) = registry.not_after_at(found, date, input).await.map_err(Error::RuleFailed)?
        && starts_at > latest
    {
        let rule = found.spec.not_after.as_ref().map_or("", |rule| rule.name.as_str());
        let latest = reasons::local_time(latest, registry.zone);
        effects.push(if ignore_conditions {
            format!("{date}'s latest start was {latest} ({rule}); {anyway}.")
        } else {
            format!("Would end as expired: its latest start was {latest} ({rule}).")
        });
    }
    Ok(effects)
}
