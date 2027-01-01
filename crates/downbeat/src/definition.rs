//! `Definition`: the complete description of one product's task system.

use std::convert::Infallible;
use std::fmt::Display;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use crate::access::{Access, AccessResult, Who};
use crate::events::EventDelivery;
use crate::pipeline::Pipeline;
use crate::state::LazyState;
use crate::task::ProgramEnv;

pub(crate) type AccessHook = Arc<dyn Fn(Who) -> BoxFuture<'static, Result<Access, String>> + Send + Sync>;
pub(crate) type OnEvent = Arc<dyn Fn(EventDelivery) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
pub(crate) type PipelineFn<S> = Arc<dyn Fn(&mut Pipeline<S>) + Send + Sync>;

/// The complete description of one product's task system: its zone, how to build its state, its
/// pipelines and through them every task, and its callbacks.
///
/// `S` is the state tasks take by reference (`state: &S`), such as a struct holding a database
/// pool; `()` for a definition without one. A task that takes another state does not compile in
/// its pipelines.
///
/// It describes; it does not run, and it holds no built state. The engine calls the product's
/// describing function in every process it starts, so that function must have no effects of its own.
pub struct Definition<S = ()> {
    pub(crate) zone: String,
    pub(crate) state: Arc<LazyState<S>>,
    pub(crate) pipelines: Vec<(String, PipelineFn<S>)>,
    pub(crate) access_for: Option<AccessHook>,
    pub(crate) access_for_twice: bool,
    pub(crate) roles: Vec<(String, Access)>,
    pub(crate) on_event: Option<OnEvent>,
    pub(crate) log_link: Option<String>,
    pub(crate) program_env: ProgramEnv,
    pub(crate) settings: Settings,
    pub(crate) migrations: Migrations,
}

impl<S> std::fmt::Debug for Definition<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pipelines: Vec<&str> = self.pipelines.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("Definition")
            .field("zone", &self.zone)
            .field("state", &std::any::type_name::<S>())
            .field("pipelines", &pipelines)
            .finish_non_exhaustive()
    }
}

impl Definition {
    /// A definition whose schedules are written in this IANA time zone, such as `"Asia/Kolkata"` or
    /// `"UTC"`, and whose tasks take no state. There is no implicit UTC.
    pub fn new(zone: &str) -> Self {
        Definition::with_state(zone, || async {})
    }
}

impl<S: Send + Sync + 'static> Definition<S> {
    /// A definition whose schedules are written in this IANA time zone, such as `"Asia/Kolkata"` or
    /// `"UTC"`, and whose tasks may take `&S`. There is no implicit UTC.
    ///
    /// `build` is an async function or closure that returns the state, or a `Result` of it. It runs
    /// lazily, at most once per process, when a task that takes the state is first called there;
    /// never in the server, `check`, or a process that only builds the definition. When it fails,
    /// that call fails as an error with its text, and the next call tries again.
    pub fn with_state<B, M>(zone: &str, build: B) -> Self
    where
        B: BuildsState<S, M>,
    {
        Definition {
            zone: zone.to_owned(),
            state: Arc::new(build.into_lazy_state()),
            pipelines: Vec::new(),
            access_for: None,
            access_for_twice: false,
            roles: Vec::new(),
            on_event: None,
            log_link: None,
            program_env: ProgramEnv::default(),
            settings: Settings::DEFAULT,
            migrations: Migrations::default(),
        }
    }
}

impl<S> Definition<S> {
    /// The engine's timings, when the defaults do not fit.
    #[must_use]
    pub fn settings(mut self, settings: Settings) -> Self {
        self.settings = settings;
        self
    }

    /// Whether processes bring the `downbeat` schema up to date when they connect: automatically
    /// (the default), or only through a separate step, `<binary> migrate` or [`crate::migrate`].
    #[must_use]
    pub fn migrations(mut self, migrations: Migrations) -> Self {
        self.migrations = migrations;
        self
    }

    /// A pipeline: a named group of tasks written in one function, or in a closure that captures
    /// what the product's deployment needs, such as which schedules it has.
    #[must_use]
    pub fn pipeline(mut self, name: &str, pipeline: impl Fn(&mut Pipeline<S>) + Send + Sync + 'static) -> Self {
        self.pipelines.push((name.to_owned(), Arc::new(pipeline)));
        self
    }

    /// Decides what access each caller holds for console requests and RPC calls.
    ///
    /// Called on every request with the authenticated [`Who`] (never with `&S`, because the server
    /// never builds worker task state). Each call runs under a 5-second timeout and a panic guard;
    /// errors, timeouts and panics fail closed (`503` in the console without clearing the session
    /// cookie, and `ErrorCode::Internal` over RPC).
    ///
    /// downbeat does not cache the returned [`Access`]. If the callback queries a database or
    /// external service, cache or handle fallbacks inside the callback, and initialize any
    /// database pool lazily on first call rather than when building the [`Definition`], because
    /// `check` runs without a Tokio runtime.
    #[must_use]
    pub fn access_for<F, Fut>(mut self, decide: F) -> Self
    where
        F: Fn(Who) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: AccessResult,
    {
        if self.access_for.is_some() {
            self.access_for_twice = true;
        }
        let decide = Arc::new(decide);
        self.access_for = Some(Arc::new(move |who| {
            let decide = Arc::clone(&decide);
            Box::pin(async move { decide(who).await.into_access_result() })
        }));
        self
    }

    /// Defines a named custom role that can be granted to people or API keys when
    /// `DOWNBEAT_DATABASE_ROLES=true` (or previewed via `DOWNBEAT_LOCAL_ROLE` in
    /// `DOWNBEAT_LOCAL=true` mode).
    ///
    /// Role names use only ASCII letters, digits, `_` and `-`, must be unique, and cannot reuse
    /// the built-in names `viewer`, `operator`, or `admin`. Each role must grant view permission
    /// or at least one action, and custom roles cannot be combined with [`Definition::access_for`].
    #[must_use]
    pub fn role(mut self, name: &str, access: Access) -> Self {
        self.roles.push((name.to_owned(), access));
        self
    }

    /// Called for every finished run and every event (a lost worker, an overdue task, dropped
    /// occurrences), at least once. The callback returns nothing, or a `Result` whose
    /// error is retried five minutes later. It reports and starts no task: what follows a run is
    /// linked in its pipeline, where `check` and the console see it.
    #[must_use]
    pub fn on_event<F, Fut>(mut self, callback: F) -> Self
    where
        F: Fn(EventDelivery) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: CallbackResult,
    {
        let callback = Arc::new(callback);
        self.on_event = Some(Arc::new(move |delivery| {
            let callback = Arc::clone(&callback);
            Box::pin(async move { callback(delivery).await.into_result() })
        }));
        self
    }

    /// A link to the product's log system for each run, with `{run_id}` replaced.
    #[must_use]
    pub fn log_link(mut self, template: &str) -> Self {
        self.log_link = Some(template.to_owned());
        self
    }

    /// Copy these variables from the worker's environment into every program a task runs, beside
    /// the names each program passes itself.
    #[must_use]
    pub fn pass_env<I, N>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = N>,
        N: Into<String>,
    {
        self.program_env.pass.extend(names.into_iter().map(Into::into));
        self
    }

    /// The same as [`Definition::pass_env`], for variables whose values downbeat hides wherever a
    /// program's standard output and standard error go, as `Program::pass_secret_env` does.
    #[must_use]
    pub fn pass_secret_env<I, N>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = N>,
        N: Into<String>,
    {
        self.program_env.secret.extend(names.into_iter().map(Into::into));
        self
    }
}

/// What [`Definition::with_state`] takes: an async function or closure that returns the state, or
/// a `Result` of it. `M` tells the two shapes apart and is always inferred. Unexported, so no
/// product implements or names it.
#[doc(hidden)]
pub trait BuildsState<S, M> {
    /// The state's lazy holder, which runs this builder on first use.
    fn into_lazy_state(self) -> LazyState<S>;
}

/// The marker of a builder that returns the state itself.
#[doc(hidden)]
#[derive(Debug)]
pub struct ReturnsState;

/// The marker of a builder that returns a `Result` of the state, with its error type.
#[doc(hidden)]
#[derive(Debug)]
pub struct ReturnsResult<E>(PhantomData<E>);

impl<S, F, Fut> BuildsState<S, ReturnsState> for F
where
    S: Send + Sync + 'static,
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = S> + Send + 'static,
{
    fn into_lazy_state(self) -> LazyState<S> {
        LazyState::new(move || {
            let building = self();
            async move { Ok::<_, Infallible>(building.await) }
        })
    }
}

impl<S, E, F, Fut> BuildsState<S, ReturnsResult<E>> for F
where
    S: Send + Sync + 'static,
    E: Display,
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<S, E>> + Send + 'static,
{
    fn into_lazy_state(self) -> LazyState<S> {
        LazyState::new(self)
    }
}

/// What a callback such as [`Definition::on_event`] may return: nothing, when it cannot fail, or
/// a `Result` whose error is displayed.
pub trait CallbackResult {
    /// The error's text, if the callback failed.
    fn into_result(self) -> Result<(), String>;
}

impl CallbackResult for () {
    fn into_result(self) -> Result<(), String> {
        Ok(())
    }
}

impl<E: Display> CallbackResult for Result<(), E> {
    fn into_result(self) -> Result<(), String> {
        self.map_err(|error| error.to_string())
    }
}

/// Whether processes bring the `downbeat` schema up to date when they connect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Migrations {
    /// Every role and [`crate::InAppClient`] migrates when it connects, under a lock, so processes
    /// starting together are safe.
    #[default]
    Automatic,
    /// Nothing migrates when it connects: run `<binary> migrate` or [`crate::migrate`] first, as a
    /// separate deploy step. A process whose schema lacks a migration it knows refuses to start.
    Manual,
}

/// How a function that ends with `Ok` after a worker's shutdown asked it to stop ends.
/// After a timeout or a cancel, the stop decides whatever it returns, under either.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum OkAfterStop {
    /// The `Ok` is kept: the run succeeds with its output.
    #[default]
    Succeeded,
    /// The `Ok` is discarded: the run goes back to the queue as interrupted, spending no retry, as
    /// if it had not returned in time.
    Stopped,
}

/// The engine's timings. The defaults fit a platform that allows 30 seconds between SIGTERM and
/// SIGKILL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// How often a worker renews the leases of its runs.
    pub heartbeat: Duration,
    /// How long a run stays owned without a renewal.
    pub lease: Duration,
    /// How long a function has to stop after it is asked to, before its process is killed.
    pub time_to_stop: Duration,
    /// The time the platform allows between SIGTERM and SIGKILL. On shutdown a worker waits for
    /// functions to end on their own for what is left of it after `time_to_stop` and five seconds
    /// to release its runs.
    pub shutdown_within: Duration,
    /// How often servers and workers look for work.
    pub poll: Duration,
    /// How often a server checks watched tasks for overdue runs.
    pub watch_every: Duration,
    /// How long a new child process has to build the definition and report ready before it is killed.
    pub child_ready_within: Duration,
    /// How an `Ok` returned after a shutdown's stop request ends.
    pub ok_after_stop: OkAfterStop,
}

impl Default for Settings {
    fn default() -> Self {
        Settings::DEFAULT
    }
}

impl Settings {
    /// The defaults, so a product changes some timings with `..Settings::DEFAULT`.
    pub const DEFAULT: Settings = Settings {
        heartbeat: Duration::from_secs(15),
        lease: Duration::from_secs(180),
        time_to_stop: Duration::from_secs(10),
        shutdown_within: Duration::from_secs(30),
        poll: Duration::from_secs(1),
        watch_every: Duration::from_secs(30),
        child_ready_within: Duration::from_secs(60),
        ok_after_stop: OkAfterStop::Succeeded,
    };

    /// Shutdown keeps this long to release runs back to the queue.
    pub(crate) const RELEASE_TIME: Duration = Duration::from_secs(5);

    /// Why a lease could not be kept, or a loop could not tick, with these settings, if not.
    pub(crate) fn timing_problems(&self) -> Vec<String> {
        let lease =
            self.heartbeat.checked_mul(2).is_none_or(|min_lease| self.lease < min_lease).then(|| {
                format!("the lease ({:?}) must be at least two heartbeats ({:?})", self.lease, self.heartbeat)
            });
        // Zero intervals cannot tick, spin loops, or leave no stop grace.
        let zero = [
            ("heartbeat", self.heartbeat),
            ("time_to_stop", self.time_to_stop),
            ("poll", self.poll),
            ("watch_every", self.watch_every),
            ("child_ready_within", self.child_ready_within),
        ]
        .into_iter()
        .filter(|(_, every)| every.is_zero())
        .map(|(name, _)| format!("the {name} must be more than zero"));
        lease.into_iter().chain(zero).collect()
    }

    /// On shutdown, how long a worker waits for functions to end on their own: what `shutdown_within`
    /// leaves after `time_to_stop` and the release time.
    pub(crate) fn drain(&self) -> Duration {
        self.shutdown_within.saturating_sub(self.time_to_stop.saturating_add(Self::RELEASE_TIME))
    }

    /// Why a worker cannot start with these settings, if it cannot.
    pub(crate) fn shutdown_problem(&self) -> Option<String> {
        self.drain().is_zero().then(|| {
            format!(
                "shutdown_within ({:?}) leaves no time to drain after time_to_stop ({:?}) and release ({:?})",
                self.shutdown_within,
                self.time_to_stop,
                Self::RELEASE_TIME
            )
        })
    }
}
