//! `InAppClient`: starting tasks from code inside the product's binary, such as its admin server,
//! straight through the engine's tables. Programs outside the binary use the RPC.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use crate::definition::Definition;
use crate::operations::start::Idempotency;
use crate::operations::{self, Acted, Actor, Mode, Operations};
use crate::registry::Registry;
use crate::task::{Started, SupportsDryRun, Task};
use crate::{Error, Postgres, env};

/// Starts tasks from inside the product's binary.
#[derive(Clone)]
pub struct InAppClient {
    operations: Operations,
}

impl fmt::Debug for InAppClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InAppClient").finish_non_exhaustive()
    }
}

impl InAppClient {
    /// Connects to the product's database, where the engine's tables are: a [`Postgres`] or its
    /// URL.
    ///
    /// # Errors
    ///
    /// When called inside a task's process, because a task never starts another: what follows a
    /// task is linked in its pipeline, where `check` and the console see it. When the definition
    /// has problems `check` would report; when the database is not a Postgres URL, gives its
    /// password twice, or a variable the database library would read (`PGHOST`, `PGPASSWORD`…) is
    /// set; when it cannot be reached, runs a Postgres older than 16, or its `downbeat` schema
    /// cannot be brought up to date.
    pub async fn connect<S>(
        definition: fn() -> Definition<S>,
        database: impl Into<Postgres>,
    ) -> Result<InAppClient, Error> {
        if crate::child_process::in_child_process() || std::env::var_os(env::CHILD_FD).is_some() {
            return Err(Error::Refused(
                "InAppClient cannot connect inside a task: a task never starts another task; link what follows it in \
                 its pipeline with `.after(…)` instead"
                    .to_owned(),
            ));
        }
        let registry = Registry::build_or_explain(definition())?;
        let options = database.into().connect_options_here()?;
        let pool = crate::store::connect(options, 4, registry.migrations).await?;
        let registry = Arc::new(registry);
        Ok(InAppClient { operations: Operations::new(pool, registry) })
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
/// `dry_run: DryRun`.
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

    /// The date the run is for, in place of the default (the task's latest ready date).
    pub fn for_date(mut self, date: jiff::civil::Date) -> Self {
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
                    operations::Error::KeyUsed => Error::Refused(error.to_string()),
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
