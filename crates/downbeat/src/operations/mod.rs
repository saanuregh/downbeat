//! What people and programs can do with a server, independent of how they ask. Each operation
//! takes typed arguments and answers typed values or an [`Error`]; a changing one authorizes its
//! [`Permit`], writes its audit row with the resulting [`Permission`], and one whose effect depends
//! on the data takes a [`Mode`] and changes nothing in [`Mode::Preview`]. The transports (the RPC
//! and the console) establish the caller's permit, then render what an operation answers.
//!
//! One file per resource, as the transports file them. This module holds what they share: the
//! [`Operations`] they act on, the actor, the permit, the mode, the answer of a change, the error,
//! paging, and looking up a task or schedule by name.

#[cfg(feature = "console")]
pub(crate) mod access;
pub(crate) mod audit;
#[cfg(feature = "console")]
pub(crate) mod backfill_marks;
pub(crate) mod backfill_results;
pub(crate) mod backfills;
pub(crate) mod calendar;
pub(crate) mod chains;
#[cfg(feature = "console")]
pub(crate) mod day_state;
pub(crate) mod overrides;
#[cfg(feature = "console")]
pub(crate) mod overview;
pub(crate) mod pauses;
pub(crate) mod permit;
pub(crate) mod pipelines;
pub(crate) mod queues;
pub(crate) mod report;
pub(crate) mod runs;
pub(crate) mod schedules;
pub(crate) mod start;
pub(crate) mod start_preview;
pub(crate) mod tasks;

use std::sync::Arc;

use crate::rpc::types::{Done, Page, PageRequest, Preview, StartedBy};
use sqlx::PgPool;
use uuid::Uuid;

use crate::registry::{RegisteredTask, Registry};
use crate::schedule::CompiledSchedule;

pub(crate) use permit::{AdminPermission, Permission, Permit};

/// What every operation acts on: the server's database and the product's definition.
#[derive(Debug, Clone)]
pub(crate) struct Operations {
    pool: PgPool,
    registry: Arc<Registry>,
}

impl Operations {
    pub(crate) fn new(pool: PgPool, registry: Arc<Registry>) -> Operations {
        Operations { pool, registry }
    }

    #[cfg(feature = "console")]
    pub(crate) fn registry(&self) -> &Registry {
        &self.registry
    }
}

/// Who acts, as the audit and a run they start record them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Actor {
    /// A person, named by their email.
    #[cfg(feature = "console")]
    Person { email: String },
    /// An RPC client acting for itself, named as its caller.
    Client { name: String },
    /// Trusted in-process code calling through `InAppClient`.
    InApp { name: String },
}

impl Actor {
    /// The name the audit and a started run's `actor` record.
    pub(crate) fn audit_name(&self) -> &str {
        match self {
            #[cfg(feature = "console")]
            Actor::Person { email } => email,
            Actor::Client { name } | Actor::InApp { name } => name,
        }
    }

    /// What a run this actor starts says started it.
    pub(crate) fn started_by(&self) -> StartedBy {
        match self {
            #[cfg(feature = "console")]
            Actor::Person { .. } => StartedBy::Person,
            Actor::Client { .. } | Actor::InApp { .. } => StartedBy::Client,
        }
    }
}

/// Whether a changing operation only says what it would do, or does it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Change nothing; answer what applying would do.
    Preview,
    Apply,
}

/// What a changing operation answers: what it would do, or, applied, what it did (`T`).
#[derive(Debug)]
pub(crate) enum Acted<T = Done> {
    Previewed(Preview),
    Done(T),
}

impl<T> Acted<T> {
    pub(crate) fn preview(effects: Vec<String>, false_conditions: Vec<String>) -> Acted<T> {
        Acted::Previewed(Preview { effects, false_conditions })
    }
}

impl Acted {
    pub(crate) fn done(message: impl Into<String>, run_id: Option<Uuid>, id: Option<i64>) -> Acted {
        Acted::Done(done(message, run_id, id))
    }
}

/// What a changing operation did.
pub(crate) fn done(message: impl Into<String>, run_id: Option<Uuid>, id: Option<i64>) -> Done {
    Done { message: message.into(), run_id, id, ids: Vec::new() }
}

/// Why an operation refused or failed. Each message is a sentence for whoever asked.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The caller is not allowed to perform this action on this target.
    #[error("{0}")]
    Forbidden(String),
    /// What the request names does not exist.
    #[error("{0}")]
    NotFound(String),
    /// The request itself is malformed, such as a cursor this API never returned.
    #[error("{0}")]
    BadRequest(String),
    /// The request is well formed but the state it acts on does not allow it now.
    #[error("{0}")]
    Conflict(String),
    /// The request's idempotency key was used before, for another request.
    #[error("this idempotency key was used for a different start; use a new key for a new request")]
    KeyUsed,
    /// A value in the request does not fit what it is for, such as an output that does not match
    /// the task's output type.
    #[error("{0}")]
    BadInput(String),
    /// A rule of the product, a `dates` rule or a schedule's rule, failed: the product's code
    /// failed, not the request. Holds the rule's failure.
    #[error("a rule of the product failed, not the request: {0}")]
    RuleFailed(String),
    #[error("the server's database failed")]
    Database(#[source] sqlx::Error),
}

impl From<sqlx::Error> for Error {
    /// A value from the request that Postgres cannot hold is bad input: a date or time outside its
    /// range (22008), or a NUL character in a text (22021). Trying again would not mend it.
    fn from(error: sqlx::Error) -> Error {
        match &error {
            sqlx::Error::Database(refused) if matches!(refused.code().as_deref(), Some("22008" | "22021")) => {
                tracing::warn!(%error, "the database refused a value of a request");
                Error::BadInput(format!("the database cannot hold a value of the request: {}", refused.message()))
            }
            _ => Error::Database(error),
        }
    }
}

/// The most items one page returns.
const MAX_PAGE: i64 = 200;

/// How many items a page holds when the caller does not say.
const DEFAULT_PAGE: i64 = 50;

/// How many items a page holds: its `limit`, or [`DEFAULT_PAGE`], and never more than [`MAX_PAGE`].
pub(crate) fn page_size(page: &PageRequest) -> i64 {
    page.limit.map_or(DEFAULT_PAGE, i64::from).clamp(1, MAX_PAGE)
}

/// A page of `items`, which were fetched with one more than `size` so that the extra one says
/// another page follows; the next page then starts after the cursor of this page's last item.
pub(crate) fn page_of<T>(mut items: Vec<T>, size: i64, cursor: impl Fn(&T) -> String) -> Page<T> {
    let size = usize::try_from(size).unwrap_or(0);
    let more = items.len() > size;
    items.truncate(size);
    let next_cursor = if more { items.last().map(cursor) } else { None };
    Page { items, next_cursor }
}

/// The id a list's cursor holds.
pub(crate) fn id_cursor(text: &str) -> Result<i64, Error> {
    text.parse().map_err(|_| bad_cursor())
}

fn bad_cursor() -> Error {
    Error::BadRequest("the cursor is not one this API returned".to_owned())
}

/// The names of the tasks a task follows, across its links, each once; none without one.
pub(crate) fn parents(task: &RegisteredTask) -> Vec<String> {
    task.parents().into_iter().map(str::to_owned).collect()
}

pub(crate) fn no_task(name: &str) -> Error {
    Error::NotFound(format!("there is no task named {name}"))
}

pub(crate) fn task<'a>(registry: &'a Registry, name: &str) -> Result<&'a RegisteredTask, Error> {
    registry.task(name).ok_or_else(|| no_task(name))
}

/// Refuses every start of a task that is off in this deployment as `conflict`, before its rules
/// or the input are looked at.
pub(crate) fn refuse_off(found: &RegisteredTask) -> Result<(), Error> {
    crate::starting::refuse_off(found).map_err(|error| Error::Conflict(error.to_string()))
}

pub(crate) fn no_schedule(name: &str) -> Error {
    Error::NotFound(format!("there is no schedule named {name}"))
}

pub(crate) fn known_schedule<'a>(registry: &'a Registry, name: &str) -> Result<&'a CompiledSchedule, Error> {
    registry.schedules.get(name).ok_or_else(|| no_schedule(name))
}

#[cfg(test)]
mod tests {
    use super::page_size;
    use crate::rpc::types::PageRequest;

    #[test]
    fn a_page_holds_fifty_items_by_default_and_from_one_to_two_hundred() {
        assert_eq!(page_size(&PageRequest::new()), 50);
        for (limit, size) in [(0, 1), (1, 1), (7, 7), (200, 200), (201, 200), (5000, 200), (u32::MAX, 200)] {
            assert_eq!(page_size(&PageRequest::new().limit(limit)), size, "limit {limit}");
        }
    }
}
