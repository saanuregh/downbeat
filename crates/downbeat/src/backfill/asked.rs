//! A backfill as its preview and its driver ask about it: which dates it has, on which of them something
//! is missing, and what it would do. The product's rules are asked many times, so on a thread that may
//! block.

use std::sync::Arc;

use jiff::civil::{Date, DateArithmetic};
use serde_json::Value;
use sqlx::PgPool;

use super::choices::Choices;
use super::plan::{DATES_LOOKED_AT, Plan, dates_missing_something, plan};
use crate::chain_plan::facts::Wanted;
use crate::chain_plan::{NotAnswered, Route, off_thread};
use crate::registry::{RegisteredTask, Registry};

/// The task, the input its runs take and what was chosen for the tasks.
#[derive(Clone)]
pub(crate) struct Asked(Arc<Inner>);

struct Inner {
    registry: Arc<Registry>,
    task: String,
    input: Value,
    choices: Choices,
}

impl Inner {
    fn task(&self) -> Result<&RegisteredTask, String> {
        self.registry.task(&self.task).ok_or_else(|| format!("task {} is not in this build", self.task))
    }

    fn route(&self) -> Result<Route<'_>, String> {
        Ok(Route::of_backfill(&self.registry, self.task()?, self.input.clone(), &self.choices))
    }
}

impl Asked {
    pub(crate) fn new(registry: Arc<Registry>, task: String, input: Value, choices: Choices) -> Asked {
        Asked(Arc::new(Inner { registry, task, input, choices }))
    }

    async fn ask<T: Send + 'static>(
        &self,
        question: impl FnOnce(&Inner) -> Result<T, String> + Send + 'static,
    ) -> Result<T, NotAnswered> {
        let inner = Arc::clone(&self.0);
        off_thread(move || question(&inner)).await
    }

    /// The dates of the range its task's `dates` rule has.
    pub(crate) async fn dates(&self, from: Date, to: Date) -> Result<Vec<Date>, NotAnswered> {
        self.ask(move |asked| asked.task()?.dates_in(from, to, Some(&asked.input)).collect()).await
    }

    /// Of these dates, those on which something the backfill would run is missing.
    pub(crate) async fn missing(&self, pool: &PgPool, dates: Vec<Date>) -> Result<Vec<Date>, NotAnswered> {
        let wanted = self.ask(|asked| Wanted::of(&asked.route()?, true)).await?;
        let now = crate::store::database_now(pool).await?;
        let mut missing = Vec::new();
        for some in dates.chunks(DATES_LOOKED_AT) {
            let (facts, some) = (wanted.read(pool, some).await?, some.to_vec());
            let found =
                move |asked: &Inner| dates_missing_something(&asked.registry, &asked.route()?, &some, &facts, now);
            missing.extend(self.ask(found).await?);
        }
        Ok(missing)
    }

    /// The first date from `from` through `to` on which something is missing. It looks a few weeks
    /// ahead at a time, because the next date is usually near.
    pub(crate) async fn first_missing(
        &self,
        pool: &PgPool,
        mut from: Date,
        to: Date,
    ) -> Result<Option<Date>, NotAnswered> {
        while from <= to {
            let through = from.saturating_add(DateArithmetic::from(jiff::Span::new().days(60))).min(to);
            let dates = self.dates(from, through).await?;
            if let Some(&first) = self.missing(pool, dates).await?.first() {
                return Ok(Some(first));
            }
            let Ok(next) = through.tomorrow() else { break };
            from = next;
        }
        Ok(None)
    }

    /// What the backfill would do on these dates.
    pub(crate) async fn plan(&self, pool: &PgPool, dates: Vec<Date>) -> Result<Plan, NotAnswered> {
        let wanted = self.ask(|asked| Wanted::of(&asked.route()?, false)).await?;
        let facts = wanted.read_for_preview(pool, &dates[..dates.len().min(DATES_LOOKED_AT)]).await?;
        let now = crate::store::database_now(pool).await?;
        self.ask(move |asked| plan(&asked.registry, &asked.route()?, &dates, &facts, now)).await
    }
}
