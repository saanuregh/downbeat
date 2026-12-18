//! The test product as a program calls it: through `downbeat::rpc::Client`, with the `DOWNBEAT_LOCAL` key
//! or a key `DOWNBEAT_API_KEYS` lists, or with raw bodies to see each JSON-RPC answer as it is.
//!
//! Every `*_rpc*` function starts the product and answers an [`Rpc`] once its RPC answers. A call
//! on [`Rpc`] that must succeed panics otherwise; [`Rpc::start`] writes a start whose result or
//! refusal the test reads.

use downbeat::rpc::types::{
    ErrorCode, PauseKind, PauseRequest, Preview, QueuedBecause, RunView, StartRequest, Started, TaskView,
};
use downbeat::rpc::{Client, Code, Error, LOCAL_DEVELOPMENT_KEY, Method, Previewable, methods};
use downbeat_e2e::ScheduleGroup;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Debug;
use uuid::Uuid;

use super::{App, Database, free_port, with_api_keys};

/// The name of [`keyed_rpc`]'s API key, as the audit records it.
pub const CALLER: &str = "product";

/// The caller `DOWNBEAT_LOCAL` trusts, as the audit records it.
pub const LOCAL: &str = "local";

/// The test product running, and a client calling its RPC.
pub struct Rpc {
    pub app: App,
    pub client: Client,
    /// The RPC's base URL, such as `http://127.0.0.1:20001`.
    pub base: String,
    /// The key `client` calls with.
    pub key: String,
}

/// `server worker` with `DOWNBEAT_QUEUES=default=2` and `DOWNBEAT_LOCAL=true`, with the base
/// schedules.
pub async fn local_rpc(database: &Database) -> Rpc {
    local_rpc_in(database, ScheduleGroup::Base).await
}

/// The same, with this group's schedules too (`Ticker` turns on the every-second schedule, `Rules`
/// the rule schedules).
pub async fn local_rpc_in(database: &Database, schedules: ScheduleGroup) -> Rpc {
    local_rpc_with(database, &["server", "worker"], schedules, &[("DOWNBEAT_QUEUES", "default=2")]).await
}

/// A fresh database and [`local_rpc`] on it.
pub async fn fresh_local_rpc() -> (Database, Rpc) {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    (database, rpc)
}

/// A server with `DOWNBEAT_LOCAL=true` and no worker, so runs stay queued.
pub async fn local_rpc_without_worker(database: &Database) -> Rpc {
    local_rpc_with(database, &["server"], ScheduleGroup::Base, &[]).await
}

/// The test product with these roles and `DOWNBEAT_LOCAL=true` on a free port, with this group's
/// schedules and extra environment variables, calling with the development key.
pub async fn local_rpc_with(
    database: &Database,
    roles: &[&str],
    schedules: ScheduleGroup,
    env: &[(&str, &str)],
) -> Rpc {
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let mut env = env.to_vec();
    env.extend([("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LISTEN", &listen)]);
    let app = App::with_env(database, roles, schedules, &env);
    super::wait_until_up(&base).await;
    let client = Client::new(&base, LOCAL_DEVELOPMENT_KEY);
    Rpc { app, client, base, key: LOCAL_DEVELOPMENT_KEY.to_owned() }
}

/// `server worker` with `DOWNBEAT_QUEUES=default=2` and `DOWNBEAT_API_KEYS` trusting a new key named
/// [`CALLER`], calling with that key.
pub async fn keyed_rpc(database: &Database) -> Rpc {
    keyed_rpc_with_api_keys(database, "").await
}

/// The same, with `more` (`name=<sha256>` items) listed in `DOWNBEAT_API_KEYS` before [`CALLER`]'s.
pub async fn keyed_rpc_with_api_keys(database: &Database, more: &str) -> Rpc {
    let (key, hash) = new_key();
    let (app, base) = with_api_keys(database, &format!("{more},{CALLER}={hash}")).await;
    let client = Client::new(&base, &key);
    Rpc { app, client, base, key }
}

/// A fresh database and [`keyed_rpc`] on it.
pub async fn fresh_keyed_rpc() -> (Database, Rpc) {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    (database, rpc)
}

/// A new random key and the hex SHA-256 `DOWNBEAT_API_KEYS` lists for it.
pub fn new_key() -> (String, String) {
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let hash = hex::encode(Sha256::digest(key.as_bytes()));
    (key, hash)
}

impl Rpc {
    /// Makes a call that must succeed, and decodes its result.
    pub async fn call<M: Method + Debug>(&self, method: M) -> M::Answer {
        let called = format!("{method:?}");
        self.client.call(method).await.unwrap_or_else(|error| panic!("{called}: {error}"))
    }

    /// Asks what a call would do, which must succeed.
    pub async fn preview<M: Previewable + Debug>(&self, method: M) -> Preview {
        let called = format!("{method:?}");
        self.client.preview(method).await.unwrap_or_else(|error| panic!("{called}: {error}"))
    }

    /// Makes a call that must fail, and answers why. It takes a method struct or a [`Request`].
    pub async fn refused<M: Method + Debug>(&self, method: M) -> Error {
        let called = format!("{method:?}");
        match self.client.call(method).await {
            Ok(_) => panic!("{called} answered, not an error"),
            Err(error) => error,
        }
    }

    /// Posts `body` to `/rpc` as it is, with this key (or `key`, or none): the HTTP status and the
    /// JSON answer.
    pub async fn post(&self, body: &str, key: Option<&str>) -> (u16, Value) {
        let mut request = reqwest::Client::new()
            .post(format!("{}/rpc", self.base))
            .header("content-type", "application/json")
            .body(body.to_owned());
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap())
    }

    /// [`Rpc::post`] with this client's key.
    pub async fn post_as_caller(&self, body: &str) -> (u16, Value) {
        self.post(body, Some(&self.key)).await
    }

    /// Starts `task` with this input; the start must succeed.
    pub async fn start_task(&self, task: &str, input: impl Serialize) -> Started {
        self.call(start_call(task, self::input(input))).await
    }

    /// Starts `task` with this request; the start must succeed.
    pub async fn start_task_with(&self, task: &str, request: StartRequest) -> Started {
        self.call(start_call(task, request)).await
    }

    /// Runs `schedule` now with this request; the start must succeed.
    pub async fn run_now(&self, schedule: &str, request: StartRequest) -> Started {
        self.call(run_now_call(schedule, request)).await
    }

    /// A start of `task` with this input, to set options on and then send or preview.
    pub fn start(&self, task: &str, input: &impl Serialize) -> Start {
        Start::task(&self.client, task, input)
    }

    /// A start of the schedule's task now, with the input the schedule gives, to set options on and
    /// then send or preview.
    pub fn start_schedule(&self, schedule: &str) -> Start {
        let request = StartRequest::default();
        Start { client: self.client.clone(), target: Target::Schedule(schedule.to_owned()), request, key: None }
    }

    /// One run; it must exist.
    pub async fn run(&self, id: Uuid) -> RunView {
        self.call(methods::RunsGet { id }).await
    }

    /// One task; it must exist.
    pub async fn task(&self, name: &str) -> TaskView {
        self.call(methods::TasksGet { name: name.into() }).await
    }

    /// Retries a run through `runs.retry`, answering the new run's id.
    pub async fn retry(&self, run: Uuid) -> Result<Uuid, Error> {
        let done = self.client.call(methods::RunsRetry { id: run }).await?;
        Ok(done.run_id.expect("a retry answers the new run's id"))
    }

    /// What `runs.retry` would do, changing nothing.
    pub async fn retry_preview(&self, run: Uuid) -> Result<Preview, Error> {
        self.client.preview(methods::RunsRetry { id: run }).await
    }

    /// Pauses a schedule, task or queue named `name` until it is resumed.
    pub async fn pause_until_resumed(&self, kind: PauseKind, name: &str, note: &str) {
        let request = PauseRequest::new(note).until_resumed();
        let _: downbeat::rpc::types::Done = self.call(pause(kind, Some(name), request)).await;
    }
}

/// A start of a task with this input and every option at its default.
pub fn input(input: impl Serialize) -> StartRequest {
    StartRequest::new(serde_json::to_value(input).expect("a test input is JSON"))
}

/// `tasks.start` of `task` with this request, without an idempotency key.
pub fn start_call(task: &str, request: StartRequest) -> methods::TasksStart {
    methods::TasksStart { name: task.to_owned(), request, idempotency_key: None }
}

/// `schedules.run_now` of `schedule`, without an idempotency key.
pub fn run_now_call(schedule: &str, request: StartRequest) -> methods::SchedulesRunNow {
    methods::SchedulesRunNow { name: schedule.to_owned(), request, idempotency_key: None }
}

/// `pauses.add` of what `kind` and `name` name.
pub fn pause(kind: PauseKind, name: Option<&str>, request: PauseRequest) -> methods::PausesAdd {
    methods::PausesAdd { kind, name: name.map(Into::into), request }
}

/// `pauses.remove` of what `kind` and `name` name.
pub fn resume(kind: PauseKind, name: Option<&str>) -> methods::PausesRemove {
    methods::PausesRemove { kind, name: name.map(Into::into) }
}

/// The JSON-RPC code of a refused call, and its error word; panics on any other error.
pub fn refusal(error: &Error) -> (Code, Option<ErrorCode>) {
    match error {
        Error::Refused { code, error_code, .. } => (*code, *error_code),
        other => panic!("not a JSON-RPC error: {other}"),
    }
}

/// The sentence of a refused call; panics on any other error.
pub fn refusal_message(error: &Error) -> &str {
    match error {
        Error::Refused { message, .. } => message,
        other => panic!("not a JSON-RPC error: {other}"),
    }
}

enum Target {
    Task(String),
    Schedule(String),
}

/// A start being written: set its options, then [`Start::send`] or [`Start::preview`] it.
#[must_use = "a start does nothing until it is sent"]
pub struct Start {
    client: Client,
    target: Target,
    request: StartRequest,
    key: Option<String>,
}

impl Start {
    /// A start of `task` with this input by `client`, such as a second caller's.
    pub fn task(client: &Client, task: &str, input: &impl Serialize) -> Start {
        Start { client: client.clone(), target: Target::Task(task.to_owned()), request: self::input(input), key: None }
    }

    pub fn for_date(mut self, date: Date) -> Self {
        self.request = self.request.for_date(date);
        self
    }

    pub fn ignore_conditions(mut self) -> Self {
        self.request = self.request.ignore_conditions();
        self
    }

    pub fn dry_run(mut self) -> Self {
        self.request = self.request.dry_run();
        self
    }

    pub fn timeout(mut self, timeout: std::time::Duration) -> Self {
        self.request = self.request.timeout(timeout);
        self
    }

    pub fn no_timeout(mut self) -> Self {
        self.request = self.request.no_timeout();
        self
    }

    pub fn idempotency_key(mut self, key: &str) -> Self {
        self.key = Some(key.to_owned());
        self
    }

    pub async fn send(self) -> Result<Started, Error> {
        let Start { client, target, request, key: idempotency_key } = self;
        match target {
            Target::Task(name) => client.call(methods::TasksStart { name, request, idempotency_key }).await,
            Target::Schedule(name) => client.call(methods::SchedulesRunNow { name, request, idempotency_key }).await,
        }
    }

    pub async fn preview(self) -> Result<Preview, Error> {
        let Start { client, target, request, key: idempotency_key } = self;
        match target {
            Target::Task(name) => client.preview(methods::TasksStart { name, request, idempotency_key }).await,
            Target::Schedule(name) => client.preview(methods::SchedulesRunNow { name, request, idempotency_key }).await,
        }
    }
}

/// Starts a task with a `wait_until` an hour from now.
pub async fn start_later(rpc: &Rpc, task: &str, value: serde_json::Value) -> Uuid {
    let later = Timestamp::now() + SignedDuration::from_hours(1);
    rpc.start_task_with(task, input(value).wait_until(later)).await.run_id()
}

/// Why a queued run waits, as its word; empty when it does not.
pub async fn queued_because(rpc: &Rpc, run: Uuid) -> &'static str {
    rpc.run(run).await.queued_because.map_or("", QueuedBecause::as_str)
}

/// A pause that lasts until it is resumed.
pub fn until_resumed() -> PauseRequest {
    PauseRequest::new("testing").until_resumed()
}
