//! `Definition`: the complete description of one product's job system.

use std::fmt::Display;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;

use crate::dependencies::Dependencies;
use crate::events::EventDelivery;
use crate::job::ProgramEnv;
use crate::pipeline::Pipeline;

pub(crate) type OnEvent = Arc<dyn Fn(EventDelivery) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
pub(crate) type PipelineFn = fn(&mut Pipeline);
pub(crate) type Redact = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The complete description of one product's job system: its zone, its environments, how to build
/// each dependency, its pipelines and through them every job, and its callbacks.
///
/// It describes; it does not run, and it holds no state. The engine calls the product's
/// describing function in every process it starts, so that function must have no effects of its own.
pub struct Definition {
    pub(crate) zone: String,
    pub(crate) environments: Vec<String>,
    pub(crate) dependencies: Dependencies,
    pub(crate) pipelines: Vec<(String, PipelineFn)>,
    pub(crate) on_event: Option<OnEvent>,
    pub(crate) log_link: Option<String>,
    pub(crate) redact: Option<Redact>,
    pub(crate) program_env: ProgramEnv,
    pub(crate) settings: Settings,
    pub(crate) migrations: Migrations,
}

impl std::fmt::Debug for Definition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pipelines: Vec<&str> = self.pipelines.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("Definition")
            .field("zone", &self.zone)
            .field("environments", &self.environments)
            .field("pipelines", &pipelines)
            .finish_non_exhaustive()
    }
}

impl Definition {
    /// A definition whose schedules are written in this zone, an IANA name such as
    /// `"Asia/Kolkata"`; there is no implicit UTC. `check` refuses a name that is not a zone.
    pub fn new(zone: &str) -> Self {
        Definition {
            zone: zone.to_owned(),
            environments: Vec::new(),
            dependencies: Dependencies::default(),
            pipelines: Vec::new(),
            on_event: None,
            log_link: None,
            redact: None,
            program_env: ProgramEnv::default(),
            settings: Settings::DEFAULT,
            migrations: Migrations::default(),
        }
    }

    /// The environments the product uses. A schedule limited to another name fails `check`.
    pub fn environments(&mut self, environments: impl IntoIterator<Item = impl AsRef<str>>) {
        self.environments = environments.into_iter().map(|name| name.as_ref().to_owned()).collect();
    }

    /// The engine's timings, when the defaults do not fit.
    pub fn settings(&mut self, settings: Settings) {
        self.settings = settings;
    }

    /// Whether processes bring the `downbeat` schema up to date when they connect: automatically
    /// (the default), or only through a separate step, `<binary> migrate` or [`crate::migrate`].
    pub fn migrations(&mut self, migrations: Migrations) {
        self.migrations = migrations;
    }

    /// How to build a value jobs take by reference. Built lazily, once per process.
    pub fn provide<T, F, Fut, E>(&mut self, build: F)
    where
        T: Send + Sync + 'static,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
        E: Display,
    {
        self.dependencies.provide(build);
    }

    /// A pipeline: a named group of jobs written in one function.
    pub fn pipeline(&mut self, name: &str, pipeline: fn(&mut Pipeline)) {
        self.pipelines.push((name.to_owned(), pipeline));
    }

    /// Called for every finished run and every event (a lost worker, a slow run, an overdue job,
    /// dropped occurrences), at least once. The callback returns nothing, or a `Result` whose
    /// error is retried five minutes later.
    pub fn on_event<F, Fut>(&mut self, callback: F)
    where
        F: Fn(EventDelivery) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: CallbackResult,
    {
        self.on_event = Some(Arc::new(move |delivery| {
            let called = callback(delivery);
            Box::pin(async move { called.await.into_result() })
        }));
    }

    /// A link to the product's log system for each run, with `{run_id}` replaced.
    pub fn log_link(&mut self, template: &str) {
        self.log_link = Some(template.to_owned());
    }

    /// Copy these variables from the worker's environment into every program, program jobs' and steps'
    /// alike, beside the names each program passes itself.
    pub fn pass_env<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.program_env.pass.extend(names.into_iter().map(Into::into));
    }

    /// The same as [`Definition::pass_env`], for variables whose values downbeat hides wherever a
    /// program's standard output and standard error go, as `Program::pass_secret_env` does.
    pub fn pass_secret_env<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.program_env.secret.extend(names.into_iter().map(Into::into));
    }

    /// Runs over each line of every program's standard output and standard error, program jobs'
    /// and steps' alike, without its line ending and after the secret variables' values are
    /// hidden, before the line reaches the worker's log or the tail stored with a failed run. A
    /// line that is not UTF-8 arrives with its invalid bytes replaced. A line over 64 KiB arrives
    /// in pieces of about 64 KiB, so text split between two pieces is not seen whole. If the
    /// function panics, the line is withheld.
    pub fn redact<F>(&mut self, redact: F)
    where
        F: Fn(&str) -> String + Send + Sync + 'static,
    {
        self.redact = Some(Arc::new(redact));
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
pub enum Migrations {
    /// Every role and [`crate::InAppClient`] migrates when it connects, under a lock, so processes
    /// starting together are safe.
    #[default]
    Automatic,
    /// Nothing migrates when it connects: run `<binary> migrate` or [`crate::migrate`] first, as a
    /// separate deploy step. A process whose schema lacks a migration it knows refuses to start.
    Manual,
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
    pub kill_grace: Duration,
    /// The time the platform allows between SIGTERM and SIGKILL. On shutdown a worker waits for
    /// functions to end on their own for what is left of it after `kill_grace` and five seconds
    /// to release its runs.
    pub stop_within: Duration,
    /// How often servers and workers look for work.
    pub poll: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings::DEFAULT
    }
}

impl Settings {
    /// The defaults, a constant like [`Policy::DEFAULT`](crate::Policy::DEFAULT), so a product
    /// changes some timings with `..Settings::DEFAULT`.
    pub const DEFAULT: Settings = Settings {
        heartbeat: Duration::from_secs(15),
        lease: Duration::from_secs(180),
        kill_grace: Duration::from_secs(10),
        stop_within: Duration::from_secs(30),
        poll: Duration::from_secs(1),
    };

    /// Shutdown keeps this long to release runs back to the queue.
    pub(crate) const RELEASE_TIME: Duration = Duration::from_secs(5);

    /// Why a lease could not be kept, or a loop could not tick, with these settings, if not.
    pub(crate) fn timing_problems(&self) -> Vec<String> {
        let lease = (self.lease < self.heartbeat * 2)
            .then(|| format!("the lease ({:?}) must be at least two heartbeats ({:?})", self.lease, self.heartbeat));
        // Both pace a loop: a zero interval cannot tick, and a zero sleep spins.
        let zero = [("heartbeat", self.heartbeat), ("poll", self.poll)]
            .into_iter()
            .filter(|(_, every)| every.is_zero())
            .map(|(name, _)| format!("the {name} must be more than zero"));
        lease.into_iter().chain(zero).collect()
    }

    /// On shutdown, how long a worker waits for functions to end on their own: what `stop_within`
    /// leaves after `kill_grace` and the release time.
    pub(crate) fn drain(&self) -> Duration {
        self.stop_within.saturating_sub(self.kill_grace + Self::RELEASE_TIME)
    }

    /// Why a worker cannot start with these settings, if it cannot.
    pub(crate) fn shutdown_problem(&self) -> Option<String> {
        self.drain().is_zero().then(|| {
            format!(
                "stop_within ({:?}) leaves no time to drain after kill grace ({:?}) and release ({:?})",
                self.stop_within,
                self.kill_grace,
                Self::RELEASE_TIME
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lease_shorter_than_two_heartbeats_is_a_problem() {
        let settings =
            Settings { heartbeat: Duration::from_secs(20), lease: Duration::from_secs(30), ..Settings::DEFAULT };
        assert_eq!(settings.timing_problems().len(), 1);
        assert!(Settings::DEFAULT.timing_problems().is_empty());
    }
}
