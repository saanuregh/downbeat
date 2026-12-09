//! `InAppClient`: starting tasks from code inside the product's binary, such as its admin server,
//! straight through the engine's tables. Programs outside the binary use the RPC.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use crate::Error;
use crate::definition::Definition;
use crate::operations::start::Idempotency;
use crate::operations::{self, Acted, Actor, Mode, Operations};
use crate::registry::Registry;
use crate::starting;
use crate::store::Store;
use crate::task::{DatedTask, Started, SupportsDryRun, Task};

/// Starts tasks from inside the product's binary.
#[derive(Clone)]
pub struct InAppClient {
    operations: Operations,
    registry: Arc<Registry>,
}

impl fmt::Debug for InAppClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InAppClient").finish_non_exhaustive()
    }
}

impl InAppClient {
    /// Connects to the product's database, where the engine's tables are.
    ///
    /// # Errors
    ///
    /// When the definition has problems `check` would report, the URL is not a Postgres URL, the
    /// database cannot be reached, or its `downbeat` schema cannot be brought up to date.
    pub async fn connect<S>(definition: fn() -> Definition<S>, database_url: &str) -> Result<InAppClient, Error> {
        let registry = Registry::build_or_explain(definition())?;
        let store = Store::connect(database_url, 4, registry.migrations).await?;
        let registry = Arc::new(registry);
        Ok(InAppClient { operations: Operations::new(store.pool, Arc::clone(&registry)), registry })
    }

    /// Start a task. Await the result, optionally after setting the start's options, such as
    /// `.priority(…)` or `.wait_until(…)`, and `.actor(…)` or `.idempotency_key(…)`.
    #[allow(clippy::needless_pass_by_value)] // The input is the request's: passing it is handing it over.
    pub fn start<J: Task>(&self, _task: J, input: J::Input) -> InAppStart<'_, J> {
        InAppStart {
            task_type: PhantomData,
            client: self,
            task: J::NAME,
            request: serde_json::to_value(&input).map(crate::rpc::types::StartRequest::new),
            actor: None,
            key: None,
        }
    }
}

/// A pending start of the task `J`; await it. `.dry_run()` is only for a task whose function takes
/// `dry_run: DryRun`, and `.for_date(…)` only for a dated task.
#[must_use = "a start does nothing until it is awaited"]
pub struct InAppStart<'a, J> {
    client: &'a InAppClient,
    task: &'static str,
    request: Result<crate::rpc::types::StartRequest, serde_json::Error>,
    actor: Option<String>,
    key: Option<String>,
    task_type: PhantomData<fn() -> J>,
}

impl<J> fmt::Debug for InAppStart<'_, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InAppStart").field("task", &self.task).finish_non_exhaustive()
    }
}

impl<J: Task> InAppStart<'_, J> {
    downbeat_client::start_setters!(common, |this| this.request.as_mut().ok());

    /// A dry run: the function's `dry_run: DryRun` is on. Only for a task that takes `DryRun`.
    pub fn dry_run(mut self) -> Self
    where
        J: SupportsDryRun,
    {
        if let Ok(request) = &mut self.request {
            request.dry_run = true;
        }
        self
    }

    /// The date the run is for, in place of the default (the task's latest ready date). Only for a
    /// dated task.
    pub fn for_date(mut self, date: chrono::NaiveDate) -> Self
    where
        J: DatedTask,
    {
        if let Ok(request) = &mut self.request {
            request.for_date = Some(date);
        }
        self
    }

    /// Who is asking, for the audit trail. Default: `app`.
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    /// A key that makes repeating this request return the run it first produced.
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
}

impl<'a, J> IntoFuture for InAppStart<'a, J> {
    type Output = Result<Started, Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<Started, Error>> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let InAppStart { client, task: name, request, actor, key, task_type: _ } = self;
            let request = request.map_err(|error| Error::Input {
                message: "the task's input could not be written as JSON".to_owned(),
                source: Some(error),
            })?;
            // The refusals `Error` names by variant are checked first, so a caller can match them;
            // `operations::start` then applies every check the RPC applies.
            let task = client.registry.task(name).ok_or_else(|| Error::UnknownTask(name.to_owned()))?;
            starting::refuse_dry_run(task, request.dry_run)?;
            let actor = actor.unwrap_or_else(|| "app".to_owned());
            // Keys are unique per actor name, as they always were for in-app starts.
            let idempotency = key.map(|key| Idempotency { scope: actor.clone(), key });
            let actor = Actor::Client { name: actor };
            let acted = operations::start::start(&client.operations, &actor, Mode::Apply, name, &request, idempotency)
                .await
                .map_err(|error| match error {
                    operations::Error::NotFound(_) => Error::UnknownTask(name.to_owned()),
                    operations::Error::BadRequest(message) | operations::Error::Conflict(message) => {
                        Error::Refused(message)
                    }
                    operations::Error::BadInput(message) => Error::input(message),
                    operations::Error::RuleFailed(error) => Error::Dates { task: name.to_owned(), error },
                    operations::Error::Database(error) => Error::database(error),
                })?;
            match acted {
                Acted::Done(started) => Ok(started),
                Acted::Previewed(_) => unreachable!("an applied start answers its run"),
            }
        })
    }
}
