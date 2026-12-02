//! Starting a job on request: from a person or program through the API, from a job through
//! `run.start`, or from code in the app. One path, so every request follows the same rules.

use chrono::{DateTime, NaiveDate, Utc};
use downbeat_api::types::StartedBy;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::Error;
use crate::job::{Policy, Started, Turn};
use crate::registry::{RegisteredJob, Registry};
use crate::store::runs::{self, Created, NewRun, Place, Timeout};

/// A request to start a job, with its input already checked and hashed.
#[derive(Debug, Clone)]
pub(crate) struct StartJob {
    pub(crate) job: String,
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
    /// For a dated job, the date asked for: by the request, the run that starts it, or the
    /// schedule of a run now. Without one, the job's default date.
    pub(crate) for_date: Option<NaiveDate>,
}

/// What a person or program may choose for one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct StartOptions {
    pub(crate) priority: Option<i16>,
    pub(crate) not_before: Option<DateTime<Utc>>,
    pub(crate) dry_run: bool,
    pub(crate) without_children: bool,
    pub(crate) even_if_queued: bool,
    pub(crate) ignore_conditions: bool,
    pub(crate) timeout: Option<Timeout>,
}

impl StartOptions {
    /// The options a request asks for, however it was made: through the control API, by a job's
    /// `run.start`, or by `InAppClient`.
    pub(crate) fn from_request(request: &downbeat_api::types::StartRequest) -> Self {
        StartOptions {
            priority: request.priority,
            not_before: request.not_before,
            dry_run: request.dry_run,
            without_children: request.without_children,
            even_if_queued: request.even_if_queued,
            ignore_conditions: request.ignore_conditions,
            timeout: request.timeout_seconds.map(|seconds| {
                if seconds == 0 { Timeout::Never } else { Timeout::After(std::time::Duration::from_secs(seconds)) }
            }),
        }
    }

    /// The options that differ from a plain start, for the audit: `null` when there are none.
    fn chosen(&self) -> serde_json::Value {
        let mut chosen = serde_json::Map::new();
        if let Some(priority) = self.priority {
            chosen.insert("priority".into(), priority.into());
        }
        if let Some(not_before) = self.not_before {
            chosen.insert("not_before".into(), not_before.to_rfc3339().into());
        }
        for (name, set) in [
            ("dry_run", self.dry_run),
            ("without_children", self.without_children),
            ("even_if_queued", self.even_if_queued),
            ("ignore_conditions", self.ignore_conditions),
        ] {
            if set {
                chosen.insert(name.into(), true.into());
            }
        }
        match self.timeout {
            Some(Timeout::After(timeout)) => {
                chosen.insert("timeout".into(), crate::units::format_duration(timeout).into());
            }
            Some(Timeout::Never) => {
                chosen.insert("timeout".into(), "none".into());
            }
            None => {}
        }
        if chosen.is_empty() { serde_json::Value::Null } else { chosen.into() }
    }

    /// Rule 1 of "the same work is done once" does not apply to a deliberate run.
    pub(crate) fn deliberate(&self) -> bool {
        self.even_if_queued
            || self.dry_run
            || self.without_children
            || self.ignore_conditions
            || self.not_before.is_some()
            || self.timeout.is_some()
    }
}

/// The key a run takes turns on (rule 2), given its job's policy. Only the same work is per date:
/// `one_at_a_time` and `one_per` take turns across a dated job's dates.
pub(crate) fn turn_key(
    job: &str,
    policy: &Policy,
    for_date: Option<NaiveDate>,
    input_hash: &str,
    turn_value: Option<&str>,
) -> String {
    match policy.turn {
        Turn::SameWork => runs::same_work_key(job, for_date, Some(input_hash)),
        Turn::OneAtATime => format!("{job}:*"),
        Turn::OnePer(field) => format!("{job}:{field}={}", turn_value.unwrap_or("")),
    }
}

/// Starts a run, or refuses with [`Error::UnknownJob`], [`Error::NoDryRun`], [`Error::Dates`] or
/// [`Error::Database`].
pub(crate) async fn start(pool: &PgPool, registry: &Registry, request: StartJob) -> Result<Started, Error> {
    let job = registry.job(&request.job).ok_or_else(|| Error::UnknownJob(request.job.clone()))?;
    if request.options.dry_run && !job.spec.policy.supports_dry_run {
        return Err(Error::NoDryRun(request.job));
    }
    let date = registry
        .start_date(job, request.for_date, Utc::now())
        .await
        .map_err(|error| Error::Dates { job: request.job.clone(), error })?;
    create_started(pool, job, &request, date).await.map_err(Error::database)
}

/// `for_date` is the run's date, from [`Registry::start_date`]. A date never makes a start
/// deliberate: it is part of the same-work key, so only a run for the same date is joined.
async fn create_started(
    pool: &PgPool,
    job: &RegisteredJob,
    request: &StartJob,
    for_date: Option<NaiveDate>,
) -> sqlx::Result<Started> {
    let mut transaction = pool.begin().await?;
    // The key is claimed before the run is created. A second request with the same key waits on the
    // unique index until the first commits, then finds its run, so two retries in flight never
    // both create one.
    if let Some((actor, key)) = &request.idempotency {
        let claimed: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO downbeat.idempotency (actor, job_name, key, run_id) VALUES ($1, $2, $3, $4)
             ON CONFLICT DO NOTHING RETURNING run_id",
        )
        .bind(actor)
        .bind(&request.job)
        .bind(key)
        .bind(Uuid::nil())
        .fetch_optional(&mut *transaction)
        .await?;
        if claimed.is_none() {
            let earlier: Uuid = sqlx::query_scalar(
                "SELECT run_id FROM downbeat.idempotency WHERE actor = $1 AND job_name = $2 AND key = $3",
            )
            .bind(actor)
            .bind(&request.job)
            .bind(key)
            .fetch_one(&mut *transaction)
            .await?;
            return Ok(Started::Repeated(earlier));
        }
    }
    let policy = &job.spec.policy;
    let options = &request.options;
    let run = NewRun {
        priority: options.priority.unwrap_or(policy.priority),
        input: Some(request.input.clone()),
        input_hash: Some(request.input_hash.clone()),
        for_date,
        turn_key: Some(turn_key(&request.job, policy, for_date, &request.input_hash, request.turn_value.as_deref())),
        joins_queued_work: !options.deliberate(),
        not_before: options.not_before,
        dry_run: options.dry_run,
        ignore_conditions: options.ignore_conditions,
        without_children: options.without_children,
        timeout_override: options.timeout,
        actor: request.actor.clone(),
        schedule: request.schedule.clone(),
        ..NewRun::new(
            &request.job,
            policy,
            request.started_by,
            Place::NewChain { pipeline: job.pipeline.clone(), backfill_id: None },
        )
    };
    let created = runs::create(&mut transaction, &run).await?;
    if let Some((actor, key)) = &request.idempotency {
        sqlx::query("UPDATE downbeat.idempotency SET run_id = $4 WHERE actor = $1 AND job_name = $2 AND key = $3")
            .bind(actor)
            .bind(&request.job)
            .bind(key)
            .bind(created.run_id())
            .execute(&mut *transaction)
            .await?;
    }
    if matches!(request.started_by, StartedBy::Person | StartedBy::Program) {
        let action = if matches!(created, Created::Joined { .. }) { "start_joined" } else { "start" };
        crate::store::audit::record(
            &mut transaction,
            request.actor.as_deref().unwrap_or("unknown"),
            action,
            Some(&request.job),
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
    use crate::job::{Policy, Turn};
    use crate::store::runs::same_work_key;
    use chrono::NaiveDate;

    #[test]
    fn the_audit_names_only_the_options_chosen() {
        assert_eq!(super::StartOptions::default().chosen(), serde_json::Value::Null);
        let options = super::StartOptions { priority: Some(5), dry_run: true, ..Default::default() };
        assert_eq!(options.chosen(), serde_json::json!({ "priority": 5, "dry_run": true }));
    }

    #[test]
    fn turn_keys_of_different_kinds_never_overlap() {
        let policy = |turn| Policy { turn, ..Policy::DEFAULT };
        let hash = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        let day = NaiveDate::from_ymd_opt(2030, 1, 7);
        let keys = [
            turn_key("job", &policy(Turn::SameWork), None, hash, None),
            turn_key("job", &policy(Turn::SameWork), None, "", None),
            turn_key("job", &policy(Turn::SameWork), day, hash, None),
            turn_key("job", &policy(Turn::SameWork), day, "", None),
            turn_key("job", &policy(Turn::OneAtATime), None, hash, None),
            turn_key("job", &policy(Turn::OnePer("account")), None, hash, Some("*")),
            turn_key("job", &policy(Turn::OnePer("account")), None, hash, Some(hash)),
            turn_key("job", &policy(Turn::OnePer("account")), None, hash, Some("")),
            turn_key("job", &policy(Turn::OnePer("other")), None, hash, Some(hash)),
        ];
        let distinct: std::collections::BTreeSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), keys.len(), "{keys:#?}");
        // Every run of a job shares its turn key's prefix, and no other job's.
        assert!(keys.iter().all(|key| key.starts_with("job:") || key.starts_with("job@")), "{keys:#?}");
    }

    #[test]
    fn only_the_same_work_key_and_its_turn_are_per_date() {
        let policy = |turn| Policy { turn, ..Policy::DEFAULT };
        let (monday, tuesday) = (NaiveDate::from_ymd_opt(2030, 1, 7), NaiveDate::from_ymd_opt(2030, 1, 8));
        assert_eq!(same_work_key("job", None, Some("abc")), "job:abc", "an undated key keeps its format");
        assert_eq!(same_work_key("job", monday, Some("abc")), "job@2030-01-07:abc");
        assert_ne!(same_work_key("job", monday, Some("abc")), same_work_key("job", tuesday, Some("abc")));
        assert_ne!(same_work_key("job", monday, Some("abc")), same_work_key("job", None, Some("abc")));
        let same_work = |date| turn_key("job", &policy(Turn::SameWork), date, "abc", None);
        assert_eq!(same_work(monday), same_work_key("job", monday, Some("abc")));
        for turn in [Turn::OneAtATime, Turn::OnePer("account")] {
            let across = |date| turn_key("job", &policy(turn), date, "abc", Some("7"));
            assert_eq!(across(monday), across(tuesday), "{turn:?} takes turns across dates");
            assert_eq!(across(monday), across(None), "{turn:?} has no date in its key");
        }
    }
}
