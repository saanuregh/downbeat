//! Starting a task on request: from a person or program through the API, or from code in the
//! product. One path, so every request follows the same rules.

use crate::rpc::types::{AuditAction, StartedBy};
use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::Error;
use crate::operations;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, Occurrence, plan};
use crate::start_options::StartOptions;
use crate::store::idempotency::{self, Earlier, KeyedRequest};
use crate::store::runs::{self, Created, NewRun, Place};
use crate::task::{KeyedInput, Limits, Started, Turn};

/// A request to start a task, with its input already checked and hashed.
#[derive(Debug, Clone)]
pub(crate) struct CheckedStart {
    pub(crate) task: String,
    pub(crate) input: Value,
    pub(crate) input_hash: String,
    pub(crate) turn_value: Option<String>,
    pub(crate) options: StartOptions,
    pub(crate) started_by: StartedBy,
    pub(crate) actor: Option<String>,
    /// A key that makes repeating the request return the run it first produced.
    pub(crate) idempotency: Option<StartKey>,
    /// The schedule that supplied the input, for a schedule run now.
    pub(crate) schedule: Option<String>,
    /// The date asked for: by the request, the run that starts it, or the schedule of a run now.
    /// Without one, the task's default date.
    pub(crate) for_date: Option<Date>,
}

/// An idempotency key, unique to its scope (who asked) and the task, and the date the request named,
/// if it named one.
#[derive(Debug, Clone)]
pub(crate) struct StartKey {
    pub(crate) scope: String,
    pub(crate) key: String,
    pub(crate) for_date: Option<Date>,
}

impl CheckedStart {
    /// The request's key with what it asks, if it has one.
    pub(crate) fn keyed(&self) -> Option<KeyedRequest<'_>> {
        self.idempotency.as_ref().map(|StartKey { scope, key, for_date }| KeyedRequest {
            actor: scope,
            task: &self.task,
            key,
            request_hash: self.request_hash(*for_date),
        })
    }

    /// A hash of what the request asks: its input, the date it `named` and its options. A request
    /// sent again has the same one, also on a later day when it named no date.
    fn request_hash(&self, named: Option<Date>) -> String {
        let asked = serde_json::json!([self.input_hash, named, self.options.chosen()]);
        hex::encode(Sha256::digest(asked.to_string()))
    }
}

/// The refusal of a key used before for another request.
pub(crate) fn key_used_for_another_request() -> operations::Error {
    operations::Error::Conflict(
        "this idempotency key was used for a different start; use a new key for a new request".to_owned(),
    )
}

/// The longest `one_at_a_time_per` value a turn key holds as it is.
const LONGEST_TURN_VALUE: usize = 200;

/// The longest idempotency key, and the longest name of who sent it, so both fit in an index entry.
const LONGEST_KEY: usize = 255;

/// Refuses an idempotency key, or the name of who sent it, that could not be stored.
pub(crate) fn check_key(scope: &str, key: &str) -> Result<(), operations::Error> {
    for (what, text) in [("the idempotency key", key), ("the name of who starts it", scope)] {
        if text.len() > LONGEST_KEY || text.contains('\0') {
            return Err(operations::Error::BadRequest(format!(
                "{what} must be at most {LONGEST_KEY} bytes, without a NUL character"
            )));
        }
    }
    Ok(())
}

/// The key a run takes turns on (the turn rule), given its task's limits. Only the same work is per date:
/// `one_at_a_time_per` takes turns across a task's dates. The key is indexed, and Postgres refuses an
/// index entry over a few kilobytes, so a long value is replaced by its hash.
pub(crate) fn turn_key(
    task: &str,
    limits: &Limits,
    for_date: Date,
    input_hash: &str,
    turn_value: Option<&str>,
) -> String {
    match limits.turn {
        Turn::SameWork => format!("{task}@{for_date}:{input_hash}"),
        Turn::OneAtATimePer(field) => {
            let value = turn_value.unwrap_or("");
            // A value is JSON text, which never begins as the hash's word does.
            if value.len() > LONGEST_TURN_VALUE {
                format!("{task}:{}=sha256:{}", field.0, hex::encode(Sha256::digest(value)))
            } else {
                format!("{task}:{}={value}", field.0)
            }
        }
    }
}

/// The runs each kind of start makes, the same for the engine and the simulator.
impl NewRun {
    /// A run of `task` with its input known, which begins a chain of its own.
    pub(crate) fn of_work(
        task: &RegisteredTask,
        work: KeyedInput,
        started_by: StartedBy,
        backfill_id: Option<i64>,
        for_date: Date,
    ) -> NewRun {
        let (name, limits) = (task.spec.name, &task.spec.limits);
        let KeyedInput { input, hash, turn_value } = work;
        let place = Place::NewChain { pipeline: task.pipeline.clone(), backfill_id };
        NewRun {
            turn_key: Some(turn_key(name, limits, for_date, &hash, turn_value.as_deref())),
            input: Some(input),
            input_hash: Some(hash),
            ..NewRun::new(name, limits, started_by, place, for_date)
        }
    }

    /// The run `schedule` makes for `occurrence`, with the schedule's own window as its expiry.
    pub(crate) fn scheduled(
        registry: &Registry,
        schedule: &CompiledSchedule,
        occurrence: &Occurrence,
        work: KeyedInput,
        for_date: Date,
    ) -> Result<NewRun, String> {
        let task = registry.task_of(schedule)?;
        Ok(NewRun {
            joins_queued_work: true,
            wakes_waiting_work: task.spec.limits.if_not_ready_wait_for_next_scheduled_time(),
            due_at: Some(occurrence.at),
            expires_at: plan::run_expiry(registry, schedule, occurrence, for_date)?,
            schedule: Some(schedule.name.clone()),
            ..NewRun::of_work(task, work, StartedBy::Schedule, None, for_date)
        })
    }

    /// With what a start of a task with these limits asked for beyond its input and date.
    pub(crate) fn with_options(self, options: &StartOptions, limits: &Limits) -> NewRun {
        NewRun {
            priority: options.priority.unwrap_or(self.priority),
            joins_queued_work: !options.deliberate(),
            wakes_waiting_work: start_wakes_waiting_work(options, limits),
            not_before: options.wait_until,
            dry_run: options.dry_run,
            ignore_conditions: options.ignore_conditions,
            without_children: options.without_children,
            timeout_override: options.timeout,
            ..self
        }
    }
}

/// Whether a start with these options of a task with these limits joins and wakes a begun run of
/// the same work: it would join queued work, and the task's not-ready runs wait for its next
/// scheduled time. A start's run and its preview both ask this.
pub(crate) fn start_wakes_waiting_work(options: &StartOptions, limits: &Limits) -> bool {
    !options.deliberate() && limits.if_not_ready_wait_for_next_scheduled_time()
}

/// Refuses every start of a task that is off in this deployment, before a run exists, with
/// [`Error::Refused`]. Not a condition, so ignoring conditions does not lift it.
pub(crate) fn refuse_off(task: &RegisteredTask) -> Result<(), Error> {
    match task.off() {
        Some(reason) => Err(Error::Refused(reasons::off(task.spec.name, reason))),
        None => Ok(()),
    }
}

/// Refuses a dry run of a task whose function does not take `dry_run: DryRun`.
pub(crate) fn refuse_dry_run(task: &RegisteredTask, dry_run: bool) -> Result<(), String> {
    if task.can_run(dry_run) {
        Ok(())
    } else {
        Err(format!(
            "{} does not support dry runs; only a task whose function takes `dry_run: DryRun` can be asked",
            task.spec.name
        ))
    }
}

/// Starts a run, or refuses as an operation does: a task not in the definition, a dry run the task does not support, or a `dates` rule that failed.
pub(crate) async fn start(
    pool: &PgPool,
    registry: &Registry,
    request: CheckedStart,
) -> Result<Started, operations::Error> {
    let task = operations::task(registry, &request.task)?;
    refuse_dry_run(task, request.options.dry_run).map_err(operations::Error::BadInput)?;
    let now = match request.for_date {
        Some(_) => Timestamp::now(),
        None => crate::store::database_now(pool).await?,
    };
    let date = registry
        .start_date(task, request.for_date, Some(&request.input), now)
        .map_err(operations::Error::RuleFailed)?;
    create_started(pool, task, &request, date).await
}

/// `for_date` is the run's date, from [`Registry::start_date`]. A date never makes a start
/// deliberate: it is part of the same-work key, so only a run for the same date is joined.
async fn create_started(
    pool: &PgPool,
    task: &RegisteredTask,
    request: &CheckedStart,
    for_date: Date,
) -> Result<Started, operations::Error> {
    let mut transaction = pool.begin().await?;
    // The key is claimed before the run is created. A second request with the same key waits on the
    // unique index until the first commits, then finds its run, so two retries in flight never
    // both create one.
    let keyed = request.keyed();
    if let Some(keyed) = &keyed
        && !idempotency::claim(&mut transaction, keyed).await?
    {
        return match idempotency::earlier(&mut *transaction, keyed).await? {
            Some(Earlier::Same(run_id)) => Ok(Started::Repeated(run_id)),
            Some(Earlier::Different) => Err(key_used_for_another_request()),
            // Pruning removed the old key between the two statements.
            None => Err(operations::Error::Conflict(
                "the earlier start with this key has just expired; try again".to_owned(),
            )),
        };
    }
    let options = &request.options;
    let work = KeyedInput {
        input: request.input.clone(),
        hash: request.input_hash.clone(),
        turn_value: request.turn_value.clone(),
    };
    let run = NewRun {
        actor: request.actor.clone(),
        schedule: request.schedule.clone(),
        ..NewRun::of_work(task, work, request.started_by, None, for_date).with_options(options, &task.spec.limits)
    };
    let created = runs::create(&mut transaction, &run).await?;
    if let Some(keyed) = &keyed {
        idempotency::produced(&mut transaction, keyed, created.run_id()).await?;
    }
    if matches!(request.started_by, StartedBy::Person | StartedBy::Client) {
        let action =
            if matches!(created, Created::Joined { .. }) { AuditAction::StartJoined } else { AuditAction::Start };
        crate::store::audit::record(
            &mut transaction,
            request.actor.as_deref().unwrap_or("unknown"),
            action,
            Some(&request.task),
            Some(created.run_id()),
            request.schedule.as_deref(),
            options.chosen(),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(match created {
        Created::New { run_id, .. } => Started::New(run_id),
        Created::Joined { run_id, .. } => Started::Joined(run_id),
    })
}

#[cfg(test)]
mod tests {
    use super::turn_key;
    use crate::task::{Limits, OneAtATimePerField, Turn};

    #[test]
    fn turn_keys_of_different_kinds_never_overlap() {
        let limits = |turn| Limits { turn, ..Limits::DEFAULT };
        let hash = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        let day = jiff::civil::date(2030, 1, 7);
        let keys = [
            turn_key("task", &limits(Turn::SameWork), day, hash, None),
            turn_key("task", &limits(Turn::SameWork), day, "", None),
            turn_key("task", &limits(Turn::OneAtATimePer(OneAtATimePerField("account"))), day, hash, Some("*")),
            turn_key("task", &limits(Turn::OneAtATimePer(OneAtATimePerField("account"))), day, hash, Some(hash)),
            turn_key("task", &limits(Turn::OneAtATimePer(OneAtATimePerField("account"))), day, hash, Some("")),
            turn_key("task", &limits(Turn::OneAtATimePer(OneAtATimePerField("other"))), day, hash, Some(hash)),
        ];
        let distinct: std::collections::BTreeSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), keys.len(), "{keys:#?}");
        // Every run of a task shares its turn key's prefix, and no other task's.
        assert!(keys.iter().all(|key| key.starts_with("task:") || key.starts_with("task@")), "{keys:#?}");
    }

    #[test]
    fn only_the_same_work_turn_is_per_date() {
        let limits = |turn| Limits { turn, ..Limits::DEFAULT };
        let (monday, tuesday) = (jiff::civil::date(2030, 1, 7), jiff::civil::date(2030, 1, 8));
        let same_work = |date| turn_key("task", &limits(Turn::SameWork), date, "abc", None);
        assert_eq!(same_work(monday), "task@2030-01-07:abc");
        assert_ne!(same_work(monday), same_work(tuesday));
        let across = |date| {
            turn_key("task", &limits(Turn::OneAtATimePer(OneAtATimePerField("account"))), date, "abc", Some("7"))
        };
        assert_eq!(across(monday), across(tuesday), "one_at_a_time_per takes turns across dates");
    }

    // Postgres refuses an index entry over a few kilobytes.
    #[test]
    fn a_long_turn_value_is_shortened_and_still_tells_values_apart() {
        let limits = Limits { turn: Turn::OneAtATimePer(OneAtATimePerField("account")), ..Limits::DEFAULT };
        let day = jiff::civil::date(2030, 1, 7);
        let key = |value: &str| turn_key("task", &limits, day, "abc", Some(value));
        let long = "x".repeat(20_000);
        assert!(key(&long).len() < 300, "{}", key(&long));
        assert_eq!(key(&long), key(&long));
        assert_ne!(key(&long), key(&format!("{long}y")));
    }
}
