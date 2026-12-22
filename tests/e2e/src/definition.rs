//! The test product's definition: its state, pipelines, settings and hooks, and the group of
//! test-only schedules each process has.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use downbeat::{Definition, Migrations, OkAfterStop, Schedule, Settings};

use super::*;

/// The environment variable naming the group of test-only schedules the product has, as
/// [`ScheduleGroup::name`] gives it. Unset, it has none of them.
pub const SCHEDULES: &str = "E2E_SCHEDULES";

/// A group of the test product's schedules that only the tests asking for it have, so those
/// schedules fire in no other test. The server, its workers, their children and the test process
/// each build the definition, so a test gives them all the same group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleGroup {
    /// None of the groups: only the schedules every test has.
    Base,
    /// `ticker`, every second.
    Ticker,
    /// Schedules for tests of schedule rules, which never fire by themselves.
    Rules,
    /// The `Rules` schedules and those that fire all day, which tests drive one engine step at a
    /// time with no app running.
    Firing,
    /// The many schedules of the firing measurements.
    Measured,
}

impl ScheduleGroup {
    const NAMED: [ScheduleGroup; 4] =
        [ScheduleGroup::Ticker, ScheduleGroup::Rules, ScheduleGroup::Firing, ScheduleGroup::Measured];

    /// Its value of `E2E_SCHEDULES`; `None` for `Base`, which leaves the variable unset.
    pub fn name(self) -> Option<&'static str> {
        match self {
            ScheduleGroup::Base => None,
            ScheduleGroup::Ticker => Some("ticker"),
            ScheduleGroup::Rules => Some("rules"),
            ScheduleGroup::Firing => Some("firing"),
            ScheduleGroup::Measured => Some("measured"),
        }
    }

    /// The group `E2E_SCHEDULES` names in this process.
    ///
    /// # Panics
    ///
    /// When it names no group, so a misspelt name never silently turns schedules off.
    pub fn current() -> ScheduleGroup {
        let Ok(name) = std::env::var(SCHEDULES) else { return ScheduleGroup::Base };
        Self::NAMED
            .into_iter()
            .find(|group| group.name() == Some(name.as_str()))
            .unwrap_or_else(|| panic!("{SCHEDULES}={name} names no schedule group"))
    }

    /// `schedule`, when this group is one of `groups`, for `.schedule(…)` to add.
    pub fn when_in<I>(self, groups: &[ScheduleGroup], schedule: Schedule<I>) -> Option<Schedule<I>> {
        groups.contains(&self).then_some(schedule)
    }
}

/// The lease of the test product's settings.
pub const LEASE: Duration = Duration::from_secs(3);

/// The environment variable naming the directory `on_event` writes to.
pub const FINISHED_DIR: &str = "E2E_FINISHED_DIR";

/// When set, the test product runs with no `on_event`.
pub const WITHOUT_ON_EVENT: &str = "E2E_WITHOUT_ON_EVENT";

/// When set, every program of the test product also gets `E2E_SHARED` and the secret
/// `E2E_DEFINITION_SECRET`, through the definition. Off by default.
pub const DEFINITION_ENV: &str = "E2E_DEFINITION_ENV";

/// When set, the test product runs with the engine's default settings instead of the fast test ones.
pub const DEFAULT_SETTINGS: &str = "E2E_DEFAULT_SETTINGS";

/// When set, the test product's definition says `OkAfterStop::Stopped`.
pub const OK_AFTER_STOP_STOPPED: &str = "E2E_OK_AFTER_STOP_STOPPED";

/// When set, each build of the state leaves a file in this directory: `built-<process id>-<count>`,
/// the count being how many times this process has built it.
pub const STATE_BUILDS_DIR: &str = "E2E_STATE_BUILDS_DIR";

/// When set, building the state fails with this text.
pub const STATE_FAILS: &str = "E2E_STATE_FAILS";

/// How many times this process has built the state.
pub static STATE_BUILDS: AtomicUsize = AtomicUsize::new(0);

/// The test product's state, which `reads_the_state` takes.
#[derive(Debug)]
pub struct AppState {
    /// The id of the process that built it.
    pub built_in: u32,
}

impl AppState {
    /// Builds the state, as the engine does on a task's first use of it in a process: counted, and
    /// recorded or failed as `E2E_STATE_BUILDS_DIR` and `E2E_STATE_FAILS` ask.
    fn build() -> std::future::Ready<Result<AppState, String>> {
        let count = STATE_BUILDS.fetch_add(1, Ordering::SeqCst) + 1;
        let built_in = std::process::id();
        if let Some(dir) = std::env::var_os(STATE_BUILDS_DIR) {
            let file = std::path::Path::new(&dir).join(format!("built-{built_in}-{count}"));
            if let Err(error) = std::fs::write(file, "") {
                return std::future::ready(Err(error.to_string()));
            }
        }
        std::future::ready(match std::env::var(STATE_FAILS) {
            Ok(text) => Err(text),
            Err(_) => Ok(AppState { built_in }),
        })
    }
}

/// The test product's definition, with short timings so tests run quickly, and the schedules of
/// the group `E2E_SCHEDULES` names.
pub fn definition() -> Definition<AppState> {
    definition_for(ScheduleGroup::current())
}

/// The test product's definition with the schedules of this group.
pub fn definition_for(schedules: ScheduleGroup) -> Definition<AppState> {
    let mut definition = without_callbacks_for(schedules);
    // Each finished run is written to a file named by its id in this directory, when it is set,
    // holding its status, and to `<id>.json`, holding the delivered view; each other event to
    // `event-<id>`, holding its name. A test can make a finished run's delivery slow (a `slow`
    // file: wait three seconds first) or fail (a `refuse` file) to see how the server handles a
    // callback that is running or returns an error. A `hang` file makes every call wait a minute
    // first, longer than the server waits for one, after leaving a `hanging-<id>` file so a test
    // knows the call is waiting.
    let finished_dir = std::env::var_os(FINISHED_DIR).map(std::path::PathBuf::from);
    definition = definition.on_event(move |delivery: downbeat::EventDelivery| {
        let finished_dir = finished_dir.clone();
        async move { write_delivery(finished_dir.as_deref(), delivery).await }
    });
    definition
}

/// What `on_event` writes for one delivery into `dir`, when there is one.
async fn write_delivery(dir: Option<&std::path::Path>, delivery: downbeat::EventDelivery) -> std::io::Result<()> {
    let Some(dir) = dir else { return Ok(()) };
    if dir.join("hang").exists() {
        std::fs::write(dir.join(format!("hanging-{}", delivery.id)), "")?;
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    if let downbeat::Event::Finished(finished) = &delivery.event {
        if dir.join("slow").exists() {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        if dir.join("refuse").exists() {
            return Err(std::io::Error::other("the test refuses this delivery"));
        }
        let view = serde_json::to_vec(finished).map_err(std::io::Error::other)?;
        write_whole(dir, &format!("{}.json", delivery.id), &view)?;
        return write_whole(dir, &delivery.id, finished.status.as_str().as_bytes());
    }
    let name = serde_json::to_value(&delivery.event)
        .ok()
        .and_then(|event| event["event"].as_str().map(str::to_owned))
        .unwrap_or_default();
    write_whole(dir, &format!("event-{}", delivery.id), name.as_bytes())
}

/// Writes a file that appears with all it holds, so a test that waits for it never reads it empty.
fn write_whole(dir: &std::path::Path, name: &str, contents: &[u8]) -> std::io::Result<()> {
    // Named by process too, because two servers may deliver one event at once.
    let partial = dir.join(format!("{name}.{}.partial", std::process::id()));
    std::fs::write(&partial, contents)?;
    std::fs::rename(partial, dir.join(name))
}

/// The test product, set to leave migrating to a separate step.
pub fn definition_with_manual_migrations() -> Definition<AppState> {
    let mut definition = definition();
    definition = definition.migrations(Migrations::Manual);
    definition
}

/// The same pipelines and settings, with no `on_event`.
pub fn definition_without_callbacks() -> Definition<AppState> {
    without_callbacks_for(ScheduleGroup::current())
}

fn without_callbacks_for(schedules: ScheduleGroup) -> Definition<AppState> {
    // `tests/dates/zones.rs` sets E2E_ZONE to run the product outside UTC.
    let zone = std::env::var("E2E_ZONE").unwrap_or_else(|_| "UTC".to_owned());
    let mut definition = Definition::with_state(&zone, AppState::build);
    // `tests/command_line/migrations.rs` sets E2E_MIGRATIONS to `manual` to start the product without migrating.
    if std::env::var("E2E_MIGRATIONS").as_deref() == Ok("manual") {
        definition = definition.migrations(Migrations::Manual);
    }
    // The measurements at scale run with the engine's own defaults, as a product would.
    definition = definition.settings(if std::env::var_os(DEFAULT_SETTINGS).is_some() {
        Settings::DEFAULT
    } else {
        Settings {
            heartbeat: Duration::from_secs(1),
            lease: LEASE,
            time_to_stop: Duration::from_secs(1),
            // Leaves one second to drain, after the grace and five seconds to release runs.
            shutdown_within: Duration::from_secs(7),
            poll: Duration::from_millis(200),
            watch_every: Duration::from_secs(1),
            child_ready_within: Duration::from_secs(2),
            // `tests/lifecycle/grace.rs` sets E2E_OK_AFTER_STOP_STOPPED to hand an `Ok` at shutdown to the stop.
            ok_after_stop: if std::env::var_os(OK_AFTER_STOP_STOPPED).is_some() {
                OkAfterStop::Stopped
            } else {
                OkAfterStop::Succeeded
            },
        }
    });
    definition = definition.pipeline("basics", basics);
    definition = definition.pipeline("failures", failures);
    definition = definition.pipeline("clock", move |pipeline| clock(pipeline, schedules));
    definition = definition.pipeline("links", links);
    definition = definition
        .pipeline("scheduling_rules", move |pipeline| scheduling_tasks::scheduling_rules_tasks(pipeline, schedules));
    definition = definition
        .pipeline("condition_rules", move |pipeline| condition_tasks::condition_rules_tasks(pipeline, schedules));
    definition =
        definition.pipeline("runtime_rules", move |pipeline| runtime_tasks::runtime_rules_tasks(pipeline, schedules));
    definition =
        definition.pipeline("chain_rules", move |pipeline| chain_tasks::chain_rules_tasks(pipeline, schedules));
    definition =
        definition.pipeline("dated_rules", move |pipeline| dated_tasks::dated_rules_tasks(pipeline, schedules));
    definition = definition.pipeline("process_rules", process_tasks::process_rules_tasks);
    definition = definition.pipeline("program_steps", program_steps::program_steps_tasks);
    definition = definition.pipeline("measured", move |pipeline| measured::measured_tasks(pipeline, schedules));
    if std::env::var_os(DEFINITION_ENV).is_some() {
        definition = definition.pass_env(["E2E_SHARED"]);
        definition = definition.pass_secret_env(["E2E_DEFINITION_SECRET"]);
    }
    definition
}
