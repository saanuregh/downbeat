//! What a start would do, for its preview: to the task it starts, whose date rules a retry's preview reports
//! too, and to every task that follows it ([`crate::chain_plan`]).

use std::sync::Arc;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use uuid::Uuid;

use super::backfills::refuse as refuse_backfill;
use super::start::Asked;
use super::{Error, Operations};
use crate::chain_plan::start::{StartOf, StartRow};
use crate::chain_plan::{DependsOn, Verdict};
use crate::conditions::History as _;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::Preview;
use crate::starting::{self, CheckedStart};
use crate::store::runs;
use crate::task::Turn;
use crate::worker::StoreHistory;
use crate::{conditions, evaluate, reasons, task_waits};

/// What a start would do, for its preview.
#[derive(Debug)]
pub(crate) enum StartPreview {
    /// Nothing new: these sentences say which run answers.
    Repeated(Vec<String>),
    Plan(StartPlan),
}

/// What a start that makes or joins a run would lead to.
#[derive(Debug)]
#[cfg_attr(not(feature = "console"), allow(dead_code))]
pub(crate) struct StartPlan {
    pub(crate) for_date: Date,
    pub(crate) dry_run: bool,
    /// What no row says: where the input comes from, a pause, a day that is off.
    pub(crate) notes: Vec<String>,
    /// What the date and the conditions of the started task do to its run.
    pub(crate) own: Vec<String>,
    pub(crate) run: RunMade,
    /// The started task's row, then one for each task that follows it.
    pub(crate) rows: Vec<StartRow>,
    /// The conditions it ignores that are false now.
    pub(crate) false_conditions: Vec<String>,
    /// What the run waits for when it is not ready, as a sentence, if it waits for more than its interval.
    pub(crate) not_ready: Option<String>,
    /// What becomes of the tasks that follow, in sentences.
    after: Vec<String>,
    /// Whether a backfill of the one date could be started instead, to settle what holds a task up.
    pub(crate) can_backfill: bool,
}

/// The run a start makes, or joins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunMade {
    New { queue: String },
    JoinsBegun(Uuid),
    JoinsQueued(Uuid),
}

impl From<StartPreview> for Preview {
    fn from(preview: StartPreview) -> Preview {
        match preview {
            StartPreview::Repeated(effects) => Preview { effects, false_conditions: Vec::new() },
            StartPreview::Plan(plan) => {
                let StartPlan { for_date, dry_run, notes, own, run, rows, false_conditions, not_ready, after, .. } =
                    plan;
                let task = rows[0].task;
                let dry = if dry_run { " as a dry run" } else { "" };
                let run = match run {
                    RunMade::New { queue } => format!("Would create a run of {task} on queue {queue}."),
                    RunMade::JoinsBegun(run_id) => {
                        format!("Would join run {}, which has begun the same work.", reasons::short(run_id))
                    }
                    RunMade::JoinsQueued(run_id) => {
                        format!("Would join run {}, which is already queued for the same work.", reasons::short(run_id))
                    }
                };
                let runs = vec![format!("Would run {task} for {for_date}{dry}."), run];
                let not_ready = not_ready.into_iter().collect();
                Preview { effects: [notes, own, runs, not_ready, after].concat(), false_conditions }
            }
        }
    }
}

pub(super) async fn preview(ops: &Operations, asked: Asked<'_>) -> Result<StartPreview, Error> {
    let (found, request, notes, now) = match asked {
        Asked::Repeated { run_id, mut notes } => {
            notes.push(repeated_effect(run_id));
            return Ok(StartPreview::Repeated(notes));
        }
        Asked::New { found, checked, notes, now } => (found, checked, notes, now),
    };
    let registry = &ops.registry;
    let now = match now {
        Some(now) => now,
        None => crate::store::database_now(&ops.pool).await?,
    };
    let date = registry.start_date(found, request.for_date, Some(&request.input), now).map_err(Error::RuleFailed)?;
    // The run is prepared once it is due.
    let options = &request.options;
    let due = options.wait_until.map_or(now, |at| at.max(now));
    let ignore = options.ignore_conditions;
    let timeout = starting::timeout_of(options);
    let start = StartOf {
        registry: Arc::clone(registry),
        task: found.spec.name,
        input: request.input.clone(),
        options: options.clone(),
        schedule: request.schedule.clone(),
    };
    let mut own = date_effects(registry, found, Some(&request.input), date, ignore, timeout, due)?;
    let rows = start.plan(&ops.pool, date, due).await?;
    if !ignore {
        let unmet = unmet_skip_conditions(ops, found, &request, date).await?;
        match &rows[0].verdict {
            Verdict::Fails(error) => own.push(reasons::would_fail(error)),
            // A need that is missing now may be met by the time it is asked, and one that is met may not.
            Verdict::May(depends_on) | Verdict::MayBeBlocked(depends_on, _) | Verdict::Waits(Some(depends_on), _) => {
                own.extend(unmet.iter().map(|reason| format!("May be skipped: {reason}.")));
                if matches!(depends_on, DependsOn::Lately(..)) {
                    own.push(reasons::may_run(depends_on));
                }
            }
            _ => own.extend(unmet.iter().map(|reason| format!("Would be skipped: {reason}."))),
        }
        own.extend(would_wait(ops, found, &request.input, date, timeout, due).await?);
    }
    let false_conditions = if ignore { false_conditions(ops, found, &request, date).await? } else { Vec::new() };
    let not_ready = parks(ops, found, &request)
        .then(|| "If it is not ready, it waits for the task's next scheduled time.".to_owned());
    let after = match &rows[1..] {
        [] => vec!["Nothing would follow it.".to_owned()],
        following => reasons::would_follow(following, date, &registry.zone),
    };
    let can_backfill = rows.iter().any(|row| !row.verdict.missing().is_empty())
        && !options.dry_run
        && !options.without_children
        && refuse_backfill(found, None, !request.input.is_null(), date, date).is_ok()
        && found.has_date(date, Some(&request.input)).map_err(Error::RuleFailed)?;
    let run = run_made(ops, found, &request, date).await?;
    Ok(StartPreview::Plan(StartPlan {
        for_date: date,
        dry_run: options.dry_run,
        notes,
        own,
        run,
        rows,
        false_conditions,
        not_ready,
        after,
        can_backfill,
    }))
}

/// What a run for `date` would wait for, from the helper its look decides by
/// ([`task_waits::unmet`]), with the latest start that ends the wait; `None` when every wait holds.
async fn would_wait(
    ops: &Operations,
    found: &RegisteredTask,
    input: &Value,
    date: Date,
    timeout: Option<runs::Timeout>,
    due: Timestamp,
) -> Result<Option<String>, Error> {
    let registry = &ops.registry;
    let unmet = task_waits::unmet(registry, found, date, &StoreHistory(&ops.pool)).await?.map_err(Error::RuleFailed)?;
    if unmet.is_empty() {
        return Ok(None);
    }
    let window = found.window(date, Some(input), &registry.zone).map_err(Error::RuleFailed)?;
    let window = window.with_start_within(due, found.spec.limits.start_within);
    let latest = window.latest_start(registry.longest_call(found, timeout));
    Ok(Some(reasons::would_wait_for_tasks(&unmet, date, latest.as_ref(), &registry.zone)))
}

/// What a preview says when an earlier start with the same key and request answers instead.
fn repeated_effect(run_id: uuid::Uuid) -> String {
    format!("This was already started as run {}; nothing new would start.", reasons::short(run_id))
}

/// The run a start for `for_date` would make, or join.
async fn run_made(
    ops: &Operations,
    found: &RegisteredTask,
    request: &CheckedStart,
    for_date: Date,
) -> Result<RunMade, Error> {
    let options = &request.options;
    let name = found.spec.name;
    let begun = if starting::start_wakes_waiting_work(options, &found.spec.limits) {
        let turn_key =
            starting::turn_key(name, &found.spec.limits, for_date, &request.input_hash, request.turn_value.as_deref());
        runs::begun_for_same_work(&ops.pool, name, for_date, &request.input_hash, &turn_key).await?
    } else {
        None
    };
    if let Some(run_id) = begun {
        return Ok(RunMade::JoinsBegun(run_id));
    }
    if !starting::deliberate(options)
        && let Some(run_id) = runs::queued_for_same_work(&ops.pool, name, for_date, &request.input_hash).await?
    {
        return Ok(RunMade::JoinsQueued(run_id));
    }
    Ok(RunMade::New { queue: found.spec.limits.queue.to_string() })
}

/// Whether a run of the start that is not ready waits for its task's next scheduled time.
fn parks(ops: &Operations, found: &RegisteredTask, request: &CheckedStart) -> bool {
    conditions::waits_for_next_scheduled_time(
        &ops.registry,
        found,
        !starting::deliberate(&request.options),
        request.options.dry_run,
        Some(&request.input_hash),
    )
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
        if let Some(latest) = window.expires_before(not_before, registry.longest_call(found, timeout)) {
            let basis = reasons::latest_start_basis(&latest, &registry.zone);
            let latest = reasons::latest_start_time(&latest, &registry.zone);
            effects.push(format!("Would end as expired: its latest start was {latest} ({basis})."));
        }
    }
    Ok(effects)
}
