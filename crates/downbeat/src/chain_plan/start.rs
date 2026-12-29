//! What starting a task by hand would lead to: what becomes of it and of every task that follows it, for the
//! start's preview.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use sqlx::PgPool;

use super::facts::{Facts, Wanted};
use super::{DependsOn, Member, NotAnswered, OnDate, Over, Route, Verdict, off_thread};
use crate::dates::LatestStart;
use crate::registry::Registry;
use crate::rpc::types::StartRequest;

/// A start: the task, with its input, its options and the schedule run now, if it is one's.
#[derive(Clone)]
pub(crate) struct StartOf {
    pub(crate) registry: Arc<Registry>,
    pub(crate) task: &'static str,
    pub(crate) input: Value,
    pub(crate) options: StartRequest,
    pub(crate) schedule: Option<String>,
}

/// What becomes of one task of the chain.
#[derive(Debug)]
pub(crate) struct StartRow {
    pub(crate) task: &'static str,
    /// How many links lead to it; 0 for the task that is started.
    #[cfg_attr(not(feature = "console"), allow(dead_code))]
    pub(crate) depth: usize,
    pub(crate) verdict: Verdict,
    /// For a run that would wait for a task, be held by a pause, or expire.
    pub(crate) expiry: Option<Expiry>,
}

/// When a run that has not started expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Expiry {
    /// The time, when it is known and comes before `within` is over.
    pub(crate) latest: Option<LatestStart>,
    /// Its task's `start_within`, which counts from when it becomes due.
    pub(crate) within: Duration,
    /// Whether `latest` has passed by when the start is due.
    pub(crate) past: bool,
    /// For a task that follows and would expire because its `within` is over before its `not_before`: it
    /// starts if it is made after this.
    pub(crate) unless_made_after: Option<Timestamp>,
    pub(crate) alerts: bool,
    /// Whether it is a dry run, in whose chain no success ends a wait.
    pub(crate) dry_run: bool,
}

impl StartOf {
    fn route(&self) -> Result<Route<'_>, String> {
        let task = self.registry.task(self.task).ok_or_else(|| format!("task {} is not in this build", self.task))?;
        Ok(Route::of_start(&self.registry, task, self.input.clone(), &self.options))
    }

    /// The rows for `date`, the started task's first, for a run due at `due`.
    fn rows(&self, facts: &Facts, date: Date, due: Timestamp) -> Result<Vec<StartRow>, String> {
        let route = self.route()?;
        let mut on_date = OnDate::new(&self.registry, &route, facts, date, due).with_pauses(Over::default());
        let mut rows = Vec::new();
        for (index, member) in route.members.iter().enumerate() {
            let Some(verdict) = on_date.verdict(index)? else { continue };
            let held = matches!(verdict.depends_on(), Some(DependsOn::Paused { .. }));
            let expires = held || matches!(verdict, Verdict::Waits(..) | Verdict::Expires(_));
            let expiry = if expires { Some(self.expiry(&on_date, member, due)?) } else { None };
            rows.push(StartRow { task: member.task.spec.name, depth: member.depth, verdict, expiry });
        }
        Ok(rows)
    }

    fn expiry(&self, on_date: &OnDate<'_>, member: &Member<'_>, due: Timestamp) -> Result<Expiry, String> {
        let within = member.task.spec.limits.start_within;
        let (mut latest, mut unless_made_after) = (None, None);
        if !self.options.ignore_conditions {
            let (window, longest_call) = on_date.window(member)?;
            latest = window.latest_start(longest_call).filter(|latest| latest.at <= crate::time::plus(due, within));
            if latest.is_none()
                && let Some(not_before) = window.not_before
                && window.expires_before(not_before, longest_call).is_none()
            {
                unless_made_after = Some(crate::time::minus(not_before.at, within));
            }
        }
        // Only the started task's run is of the schedule.
        let schedule = self.schedule.as_deref().filter(|_| member.link.is_none());
        let quietly = self.registry.expires_quietly(member.task.spec.name, schedule);
        let past = latest.is_some_and(|latest| latest.at < due);
        let dry_run = self.options.dry_run;
        Ok(Expiry { latest, within, past, unless_made_after, alerts: !quietly && !dry_run, dry_run })
    }

    /// What the start would lead to, for `date` and a run due at `due`: the started task's row, then one for
    /// each task that follows it, as an indented list shows them.
    pub(crate) async fn plan(self, pool: &PgPool, date: Date, due: Timestamp) -> Result<Vec<StartRow>, NotAnswered> {
        let asked = self.clone();
        let wanted = off_thread(move || Wanted::of(&asked.route()?, false)).await?;
        let facts = wanted.read_for_preview(pool, &[date]).await?;
        off_thread(move || self.rows(&facts, date, due)).await
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests;
