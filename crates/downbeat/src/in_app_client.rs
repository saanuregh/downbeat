//! `InAppClient`: starting jobs from code inside the product's binary, such as its admin server,
//! straight through the engine's tables. Programs outside the binary use the RPC.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::Arc;

use crate::rpc::types::StartedBy;
use sqlx::PgPool;

use crate::Error;
use crate::definition::Definition;
use crate::job::{Job, KeyedInput, Started};
use crate::registry::Registry;
use crate::start_options::StartOptions;
use crate::starting::{self, CheckedStart};
use crate::store::Store;

/// Starts jobs from inside the product's binary.
#[derive(Clone)]
pub struct InAppClient {
    pool: PgPool,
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
    pub async fn connect(definition: fn() -> Definition, database_url: &str) -> Result<InAppClient, Error> {
        let environment = std::env::var(crate::env::ENVIRONMENT).ok();
        let registry = Registry::build_or_explain(definition(), environment.as_deref())?;
        let store = Store::connect(database_url, 4, registry.migrations).await?;
        Ok(InAppClient { pool: store.pool, registry: Arc::new(registry) })
    }

    /// Start a job. Await the result, optionally after setting the start's options, such as
    /// `.priority(…)` or `.not_before(…)`, and `.actor(…)` or `.idempotency_key(…)`.
    #[allow(clippy::needless_pass_by_value)] // By value, as `run.start` takes it.
    pub fn start<J: Job>(&self, _job: J, input: J::Input) -> InAppStart<'_> {
        InAppStart {
            client: self,
            job: J::NAME,
            request: serde_json::to_value(&input).map(crate::rpc::types::StartRequest::new),
            actor: None,
            key: None,
        }
    }
}

/// A pending start; await it.
#[must_use = "a start does nothing until it is awaited"]
pub struct InAppStart<'a> {
    client: &'a InAppClient,
    job: &'static str,
    request: Result<crate::rpc::types::StartRequest, serde_json::Error>,
    actor: Option<String>,
    key: Option<String>,
}

impl fmt::Debug for InAppStart<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InAppStart").field("job", &self.job).finish_non_exhaustive()
    }
}

impl InAppStart<'_> {
    downbeat_client::start_setters!(|this| this.request.as_mut().ok());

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

impl<'a> IntoFuture for InAppStart<'a> {
    type Output = Result<Started, Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<Started, Error>> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let job = self.client.registry.job(self.job).ok_or_else(|| Error::UnknownJob(self.job.to_owned()))?;
            let request = self.request.map_err(|error| Error::Input {
                message: "the job's input could not be written as JSON".to_owned(),
                source: Some(error),
            })?;
            let options = StartOptions::from_request(&request);
            let KeyedInput { input, hash: input_hash, turn_value } =
                job.spec.input_ops.keyed(self.job, request.input, true).map_err(Error::input)?;
            let actor = self.actor.unwrap_or_else(|| "app".to_owned());
            let request = CheckedStart {
                job: self.job.to_owned(),
                input,
                input_hash,
                turn_value,
                options,
                started_by: StartedBy::Client,
                idempotency: self.key.map(|key| (actor.clone(), key)),
                actor: Some(actor),
                schedule: None,
                for_date: request.for_date,
            };
            starting::start(&self.client.pool, &self.client.registry, request).await
        })
    }
}
