//! Starting a task on request: from a person or program through the API, from a task through
//! `run.start`, or from code in the product. One path, so every request follows the same rules.

use crate::rpc::types::{AuditAction, StartedBy};
use chrono::{NaiveDate, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::Error;
use crate::operations;
use crate::registry::{RegisteredTask, Registry};
use crate::start_options::StartOptions;
use crate::store::idempotency;
use crate::store::runs::{self, Created, NewRun, Place};
use crate::task::{Limits, Started, Turn};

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
    /// A key that makes repeating the request return the run it first produced: `(actor, key)`.
    pub(crate) idempotency: Option<(String, String)>,
    /// The schedule that supplied the input, for a schedule run now.
    pub(crate) schedule: Option<String>,
    /// For a dated task, the date asked for: by the request, the run that starts it, or the
    /// schedule of a run now. Without one, the task's default date.
    pub(crate) for_date: Option<NaiveDate>,
}

/// The key a run takes turns on (rule 2), given its task's limits. Only the same work is per date:
/// `one_per` takes turns across a dated task's dates. An undated task's same-work
/// key has no date, so its format is the one it always had.
pub(crate) fn turn_key(
    task: &str,
    limits: &Limits,
    for_date: Option<NaiveDate>,
    input_hash: &str,
    turn_value: Option<&str>,
) -> String {
    match limits.turn {
        Turn::SameWork => match for_date {
            Some(date) => format!("{task}@{date}:{input_hash}"),
            None => format!("{task}:{input_hash}"),
        },
        Turn::OnePer(field) => format!("{task}:{}={}", field.0, turn_value.unwrap_or("")),
    }
}

/// Refuses a dry run of a task not marked `supports_dry_run` with [`Error::NoDryRun`].
pub(crate) fn refuse_dry_run(task: &RegisteredTask, dry_run: bool) -> Result<(), Error> {
    if dry_run && !task.spec.limits.supports_dry_run { Err(Error::NoDryRun(task.spec.name.to_owned())) } else { Ok(()) }
}

/// Refuses any start of a task that does not exist in this environment with
/// [`Error::NotInEnvironment`], before a run exists. A process with no environment refuses a task
/// limited to some with [`Error::NoEnvironment`], because it cannot tell where it is.
pub(crate) fn refuse_absent(registry: &Registry, task: &RegisteredTask) -> Result<(), Error> {
    let Some(listed) = task.spec.environments else { return Ok(()) };
    let environments = || listed.iter().map(|e| (*e).to_owned()).collect();
    match &registry.environment {
        None => Err(Error::NoEnvironment { task: task.spec.name.to_owned(), environments: environments() }),
        Some(_) if task.present_here => Ok(()),
        Some(environment) => Err(Error::NotInEnvironment {
            task: task.spec.name.to_owned(),
            environments: environments(),
            environment: environment.clone(),
        }),
    }
}

/// Starts a run, or refuses as an operation does: a task not in the definition or not in this
/// environment, a dry run the task does not support, or a `dates` or `not_before` rule that failed.
pub(crate) async fn start(
    pool: &PgPool,
    registry: &Registry,
    request: CheckedStart,
) -> Result<Started, operations::Error> {
    let task = operations::task(registry, &request.task)?;
    operations::refuse_absent(registry, task)?;
    refuse_dry_run(task, request.options.dry_run).map_err(|error| operations::Error::BadInput(error.to_string()))?;
    let date = registry
        .start_date(task, request.for_date, Some(&request.input), Utc::now())
        .map_err(operations::Error::RuleFailed)?;
    Ok(create_started(pool, task, &request, date).await?)
}

/// `for_date` is the run's date, from [`Registry::start_date`]. A date never makes a start
/// deliberate: it is part of the same-work key, so only a run for the same date is joined.
async fn create_started(
    pool: &PgPool,
    task: &RegisteredTask,
    request: &CheckedStart,
    for_date: Option<NaiveDate>,
) -> sqlx::Result<Started> {
    let mut transaction = pool.begin().await?;
    // The key is claimed before the run is created. A second request with the same key waits on the
    // unique index until the first commits, then finds its run, so two retries in flight never
    // both create one.
    if let Some((actor, key)) = &request.idempotency
        && !idempotency::claim(&mut transaction, actor, &request.task, key).await?
    {
        let earlier = idempotency::run_of(&mut transaction, actor, &request.task, key).await?;
        return Ok(Started::Repeated(earlier));
    }
    let limits = &task.spec.limits;
    let options = &request.options;
    let run = NewRun {
        priority: options.priority.unwrap_or(limits.priority),
        input: Some(request.input.clone()),
        input_hash: Some(request.input_hash.clone()),
        for_date,
        turn_key: Some(turn_key(&request.task, limits, for_date, &request.input_hash, request.turn_value.as_deref())),
        joins_queued_work: !options.deliberate(),
        not_before: options.wait_until,
        dry_run: options.dry_run,
        ignore_conditions: options.ignore_conditions,
        without_children: options.without_children,
        timeout_override: options.timeout,
        actor: request.actor.clone(),
        schedule: request.schedule.clone(),
        ..NewRun::new(
            &request.task,
            limits,
            request.started_by,
            Place::NewChain { pipeline: task.pipeline.clone(), backfill_id: None },
        )
    };
    let created = runs::create(&mut transaction, &run).await?;
    if let Some((actor, key)) = &request.idempotency {
        idempotency::produced(&mut transaction, actor, &request.task, key, created.run_id()).await?;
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
    use crate::task::{Limits, OnePerField, Turn};
    use chrono::NaiveDate;

    #[test]
    fn turn_keys_of_different_kinds_never_overlap() {
        let limits = |turn| Limits { turn, ..Limits::DEFAULT };
        let hash = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        let day = NaiveDate::from_ymd_opt(2030, 1, 7);
        let keys = [
            turn_key("task", &limits(Turn::SameWork), None, hash, None),
            turn_key("task", &limits(Turn::SameWork), None, "", None),
            turn_key("task", &limits(Turn::SameWork), day, hash, None),
            turn_key("task", &limits(Turn::SameWork), day, "", None),
            turn_key("task", &limits(Turn::OnePer(OnePerField("account"))), None, hash, Some("*")),
            turn_key("task", &limits(Turn::OnePer(OnePerField("account"))), None, hash, Some(hash)),
            turn_key("task", &limits(Turn::OnePer(OnePerField("account"))), None, hash, Some("")),
            turn_key("task", &limits(Turn::OnePer(OnePerField("other"))), None, hash, Some(hash)),
        ];
        let distinct: std::collections::BTreeSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), keys.len(), "{keys:#?}");
        // Every run of a task shares its turn key's prefix, and no other task's.
        assert!(keys.iter().all(|key| key.starts_with("task:") || key.starts_with("task@")), "{keys:#?}");
    }

    #[test]
    fn only_the_same_work_turn_is_per_date() {
        let limits = |turn| Limits { turn, ..Limits::DEFAULT };
        let (monday, tuesday) = (NaiveDate::from_ymd_opt(2030, 1, 7), NaiveDate::from_ymd_opt(2030, 1, 8));
        let same_work = |date| turn_key("task", &limits(Turn::SameWork), date, "abc", None);
        assert_eq!(same_work(None), "task:abc", "an undated key keeps its format");
        assert_eq!(same_work(monday), "task@2030-01-07:abc");
        assert_ne!(same_work(monday), same_work(tuesday));
        assert_ne!(same_work(monday), same_work(None));
        let across = |date| turn_key("task", &limits(Turn::OnePer(OnePerField("account"))), date, "abc", Some("7"));
        assert_eq!(across(monday), across(tuesday), "one_per takes turns across dates");
        assert_eq!(across(monday), across(None), "one_per has no date in its key");
    }
}
