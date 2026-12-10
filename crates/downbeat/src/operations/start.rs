//! Starting a task, or a schedule's task now, and what its own date rules would do to a run, which a
//! start's preview and a retry's preview both report.

use crate::rpc::types::{StartRequest, Started};
use chrono::NaiveDate;
use serde_json::Value;

use super::{Acted, Actor, Error, Mode, Operations, known_schedule, refuse_off, task};
use crate::evaluate;
use crate::pipeline::NeedTest;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::plan::{PlanSource, ScheduleOverride};
use crate::schedule::{DayPlan, Occurrence, Verdict, plan};
use crate::start_options::StartOptions;
use crate::starting::{self, CheckedStart};
use crate::store::{history, overrides, pauses, runs};
use crate::task::KeyedInput;
use crate::units::format_duration;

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
    refuse_off(found)?;
    refuse_date_of_undated(found, request)?;
    let asked = Asked {
        task: found,
        input: request.input.clone(),
        strict: true,
        schedule: None,
        for_date: request.for_date,
        effects: Vec::new(),
    };
    start_asked(ops, actor, mode, asked, request, idempotency).await
}

/// Starts schedule `name`'s task now, with the schedule's input, as an occurrence now would: its
/// rule is asked, and a skip is refused with the rule's reason, since the person can start the task
/// itself instead. A run is for the date the rule gives, or the occurrence's own, and starts at
/// once, whatever delay the schedule has. Dated overrides do not hold it back; the preview says when
/// today is off.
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
    refuse_off(found)?;
    if !request.input.is_null() {
        return Err(Error::BadInput(format!("schedule {name} supplies the input; leave `input` out")));
    }
    refuse_date_of_undated(found, request)?;
    let now = crate::store::database_now(&ops.pool).await?;
    let occurrence = Occurrence::at_instant(now, schedule.zone);
    let chosen = match plan::ask(&ops.registry, schedule, found, &occurrence).map_err(Error::RuleFailed)? {
        Verdict::Skip(reason) => return Err(Error::Conflict(reasons::run_now_skipped(name, &reason, found.spec.name))),
        Verdict::Run { for_date } => for_date,
    };
    let input = schedule.input.clone();
    // Run now is for the date the schedule would give an occurrence now, unless the request names
    // one. On a date the task does not have, it is for the task's latest date, as any start is.
    let mut effects = vec![format!("Would take the input {input} from schedule {name}.")];
    let for_date = match (request.for_date, chosen) {
        (Some(date), _) => Some(date),
        (None, None) => None,
        (None, Some(date)) if found.has_date(date, Some(&input), ops.registry.zone).map_err(Error::RuleFailed)? => {
            Some(date)
        }
        (None, Some(date)) => {
            let latest = ops.registry.default_date(found, Some(&input), now).map_err(Error::RuleFailed)?;
            effects.push(format!(
                "{date} is not one of {}'s dates; the run is for {latest}, its latest.",
                found.spec.name
            ));
            Some(latest)
        }
    };
    if mode == Mode::Preview {
        if !schedule.delay.is_zero() {
            effects.push(format!(
                "The schedule would start an occurrence's run {} late; running it now starts it at once.",
                format_duration(schedule.delay)
            ));
        }
        if pauses::schedule_paused(&ops.pool, name).await? {
            effects.push("This schedule is paused; running it now does not resume it.".to_owned());
        }
        let overrides =
            overrides::of_schedule(&ops.pool, name).await?.into_iter().map(ScheduleOverride::from).collect::<Vec<_>>();
        match plan::plan_for(&ops.registry, schedule, &overrides, occurrence.date()) {
            Ok((DayPlan::Off(reason), PlanSource::Override)) => {
                effects.push(format!("Today is off for this schedule: {reason}; it would run anyway."));
            }
            // A date the task's own `dates` rule turns off is the task's to say, below.
            Ok(_) => {}
            Err(error) => effects.push(format!("Today's plan for this schedule could not be read: {error}.")),
        }
    }
    let asked = Asked { task: found, input, strict: false, schedule: Some(name.to_owned()), for_date, effects };
    start_asked(ops, actor, mode, asked, request, idempotency).await
}

/// A request field is never silently dropped: an undated task's run has no date, so a start that
/// names one is refused.
fn refuse_date_of_undated(found: &RegisteredTask, request: &StartRequest) -> Result<(), Error> {
    if request.for_date.is_some() && !found.spec.dated {
        return Err(Error::BadRequest(format!(
            "{} is not dated, so it takes no `for_date`; leave it out",
            found.spec.name
        )));
    }
    Ok(())
}

/// A start once its task and input are known.
struct Asked<'a> {
    task: &'a RegisteredTask,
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
    let Asked { task: found, input, strict, schedule, for_date, mut effects } = asked;
    let name = found.spec.name;
    let KeyedInput { input, hash: input_hash, turn_value } = found
        .spec
        .keyed(input, strict)
        .map_err(|error| Error::BadInput(format!("the input does not match {name}'s input type: {error}")))?;
    starting::refuse_dry_run(found, request.dry_run).map_err(|error| Error::BadInput(error.to_string()))?;
    let options = StartOptions::from_request(request);
    if mode == Mode::Preview {
        let registry = &ops.registry;
        let now = chrono::Utc::now();
        let date = registry.start_date(found, for_date, Some(&input), now).map_err(Error::RuleFailed)?;
        // The run is prepared once it is due, and an undated run's date is the date it is due.
        let due = options.wait_until.map_or(now, |at| at.max(now));
        let rules_date = registry.date_of_run(date, due);
        let ignore = options.ignore_conditions;
        effects.extend(date_effects(registry, found, Some(&input), rules_date, ignore, options.timeout, due)?);
        return preview_start(ops, found, &input, &input_hash, &options, date, effects).await;
    }
    let request = CheckedStart {
        task: name.to_owned(),
        input,
        input_hash,
        turn_value,
        options,
        started_by: actor.started_by(),
        actor: Some(actor.audit_name().to_owned()),
        // A schedule run now keys on its schedule too, so one key cannot cross a task's schedules.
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
    let started = starting::start(&ops.pool, &ops.registry, request).await?;
    Ok(Acted::Done(started))
}

/// `for_date` is the run's date, from `Registry::start_date`.
async fn preview_start(
    ops: &Operations,
    found: &RegisteredTask,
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
        _ => effects.push(format!("Would create a run of {name} on queue {}.", found.spec.limits.queue)),
    }
    let children: Vec<&str> =
        ops.registry.children_created(name, options.dry_run).map(|child| child.spec.name).collect();
    if options.without_children || children.is_empty() {
        effects.push("Nothing would follow it.".to_owned());
    } else {
        effects.push(format!("When it ends, it can start: {}.", children.join(", ")));
    }
    let false_conditions =
        if options.ignore_conditions { false_conditions(ops, found, input, for_date).await? } else { Vec::new() };
    Ok(Acted::preview(effects, false_conditions))
}

/// The conditions of a task that are false right now, for a start that would ignore them. Unlike
/// preparing a run, every condition is evaluated, and one that panics or errs counts as false.
async fn false_conditions(
    ops: &Operations,
    found: &RegisteredTask,
    input: &Value,
    for_date: Option<NaiveDate>,
) -> Result<Vec<String>, Error> {
    let mut false_now = Vec::new();
    if let Some(rule) = &found.spec.accepts
        && !evaluate::accepts(found, input).unwrap_or(false)
    {
        false_now.push(format!("{} does not accept this input", rule.name));
    }
    for need in &found.needs {
        let met = match need.test {
            NeedTest::DoneWithin(within) => history::succeeded_within(&ops.pool, need.task, within).await?,
            NeedTest::DoneOnSameDate => match for_date {
                Some(date) => {
                    ops.registry.needed_date_off(need.task, date).map_err(Error::RuleFailed)?
                        || history::succeeded_on_date(&ops.pool, need.task, date).await?
                }
                None => false,
            },
        };
        if !met {
            false_now.push(format!("needs {}", need.task));
        }
    }
    // `if_changed` is not listed: it applies only to runs a schedule or a link starts.
    Ok(false_now)
}

/// What the task's `dates` rule would do to a run for `date` prepared at `at`, as preparing it
/// would decide: skip a date it turns off, wait for a date whose `from` has not come, and expire a
/// run whose latest start (its `until`, or its `finish_by` less a call of the run's `timeout` and
/// the time to stop) has passed by the time it may start. `date` is the date the rule looks at, from
/// `Registry::date_of_run`; an `input` of `None` is not known yet.
pub(crate) fn date_effects(
    registry: &Registry,
    found: &RegisteredTask,
    input: Option<&Value>,
    date: NaiveDate,
    ignore_conditions: bool,
    timeout: Option<runs::Timeout>,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<String>, Error> {
    let Some(rule) = &found.spec.dates else { return Ok(Vec::new()) };
    let Some(is) = found.date_is(date, input, registry.zone).map_err(Error::RuleFailed)? else { return Ok(Vec::new()) };
    let (name, rule) = (found.spec.name, rule.name);
    let anyway = "it would run anyway, as conditions are ignored";
    if let Some(reason) = is.off_reason() {
        return Ok(vec![if ignore_conditions {
            format!("{date} is not one of {name}'s dates; {anyway}.")
        } else {
            format!("{date} is not one of {name}'s dates; the run would be skipped ({reason}).")
        }]);
    }
    let mut effects = Vec::new();
    let mut starts_at = at;
    if let Some(ready) = is.ready_at()
        && ready > at
    {
        let until = reasons::local_time(ready, registry.zone);
        effects.push(if ignore_conditions {
            format!("{date}'s run may not start before {until} ({rule}); {anyway}.")
        } else {
            starts_at = ready;
            format!("{date}'s run may not start yet; it would wait until {until} ({rule}).")
        });
    }
    if let Some(latest) = is.latest_start(registry.longest_call(found, timeout))
        && starts_at > latest.at
    {
        let basis = reasons::latest_start_basis(&latest, rule, registry.zone);
        let latest = reasons::latest_start_time(&latest, registry.zone);
        effects.push(if ignore_conditions {
            format!("{date}'s latest start was {latest} ({basis}); {anyway}.")
        } else {
            format!("Would end as expired: its latest start was {latest} ({basis}).")
        });
    }
    Ok(effects)
}
