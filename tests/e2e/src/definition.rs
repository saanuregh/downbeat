//! The test product's definition: its pipelines, settings, providers and hooks.

use std::time::Duration;

use downbeat::{Definition, Migrations, Settings};

use super::*;

/// The environment variable naming the directory `on_event` writes to.
pub const FINISHED_DIR: &str = "E2E_FINISHED_DIR";

/// When set, the test product runs with no `on_event`.
pub const WITHOUT_ON_EVENT: &str = "E2E_WITHOUT_ON_EVENT";

/// When set, every program of the test product also gets `E2E_SHARED` and the secret
/// `E2E_DEFINITION_SECRET`, through the definition. Off by default, so `check` still sees a
/// program job that passes nothing.
pub const DEFINITION_ENV: &str = "E2E_DEFINITION_ENV";

/// When set, the test product runs with the engine's default settings instead of the fast test ones.
pub const DEFAULT_SETTINGS: &str = "E2E_DEFAULT_SETTINGS";

/// The test product's definition, with short timings so tests run quickly.
pub fn definition() -> Definition {
    let mut definition = definition_without_callbacks();
    // Each finished run is written to a file named by its id in this directory, when it is set,
    // holding its status, to `<id>.json`, holding the delivered view, and to `<id>.environment`,
    // holding the delivery's environment; each other event to
    // `event-<id>`, holding its name. A test can make a finished run's delivery slow (a `slow`
    // file: wait three seconds first) or fail (a `refuse` file) to see how the server handles a
    // callback that is running or returns an error. A `hang` file makes every call wait a minute
    // first, longer than the server waits for one, after leaving a `hanging-<id>` file so a test
    // knows the call is waiting.
    definition.on_event(|delivery: downbeat::EventDelivery| async move {
        let Some(dir) = std::env::var_os(FINISHED_DIR) else { return Ok(()) };
        let dir = std::path::Path::new(&dir);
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
            let environment = delivery.environment.as_deref().unwrap_or("none");
            std::fs::write(dir.join(format!("{}.environment", delivery.id)), environment)?;
            let view = serde_json::to_vec(finished).map_err(std::io::Error::other)?;
            std::fs::write(dir.join(format!("{}.json", delivery.id)), view)?;
            return std::fs::write(dir.join(&delivery.id), finished.status.as_str());
        }
        let name = serde_json::to_value(&delivery.event)
            .ok()
            .and_then(|event| event["event"].as_str().map(str::to_owned))
            .unwrap_or_default();
        std::fs::write(dir.join(format!("event-{}", delivery.id)), name)
    });
    definition
}

/// The test product, set to leave migrating to a separate step.
pub fn definition_with_manual_migrations() -> Definition {
    let mut definition = definition();
    definition.migrations(Migrations::Manual);
    definition
}

/// The same pipelines and settings, with no `on_event`.
pub fn definition_without_callbacks() -> Definition {
    // `rules` is for tests of schedules that must not fire in any other test; `shifting` holds a
    // schedule that fires every hour, for the one test that needs it; `measured` holds the many
    // schedules of the firing measurements; `check_only` holds schedules only `check` sees;
    // `production` holds the job that exists only there.
    // `tests/dates/zones.rs` sets E2E_ZONE to run the product outside UTC.
    let mut definition = Definition::new(&std::env::var("E2E_ZONE").unwrap_or_else(|_| "UTC".into()));
    definition.environments([
        "test",
        "schedules",
        "rules",
        "firing",
        "shifting",
        "measured",
        "production",
        dated_jobs::CHECK_ONLY,
    ]);
    // `tests/command_line/migrations.rs` sets E2E_MIGRATIONS to `manual` to start the product without migrating.
    if std::env::var("E2E_MIGRATIONS").as_deref() == Ok("manual") {
        definition.migrations(Migrations::Manual);
    }
    // The measurements at scale run with the engine's own defaults, as a product would.
    definition.settings(if std::env::var_os(DEFAULT_SETTINGS).is_some() {
        Settings::DEFAULT
    } else {
        Settings {
            heartbeat: Duration::from_secs(1),
            lease: Duration::from_secs(3),
            kill_grace: Duration::from_secs(1),
            // Leaves one second to drain, after the grace and five seconds to release runs.
            stop_within: Duration::from_secs(7),
            poll: Duration::from_millis(200),
        }
    });
    definition.pipeline("basics", basics);
    definition.pipeline("failures", failures);
    definition.pipeline("clock", clock);
    definition.pipeline("links", links);
    definition.pipeline("scheduling_rules", scheduling_jobs::scheduling_rules_jobs);
    definition.pipeline("condition_rules", condition_jobs::condition_rules_jobs);
    definition.pipeline("runtime_rules", runtime_jobs::runtime_rules_jobs);
    definition.pipeline("chain_rules", chain_jobs::chain_rules_jobs);
    definition.pipeline("dated_rules", dated_jobs::dated_rules_jobs);
    definition.pipeline("process_rules", process_jobs::process_rules_jobs);
    definition.pipeline("program_steps", program_steps::program_steps_jobs);
    definition.pipeline("measured", measured::measured_jobs);
    definition.provide(|| async { Err::<Warehouse, _>("the warehouse is closed") });
    // The values the scheduling rules' day rules read; the calendar never loads.
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(scheduling_jobs::DayRules) });
    definition.provide(|| async { Err::<scheduling_jobs::BrokenCalendar, _>("the calendar did not load") });
    if std::env::var_os(DEFINITION_ENV).is_some() {
        definition.pass_env(["E2E_SHARED"]);
        definition.pass_secret_env(["E2E_DEFINITION_SECRET"]);
    }
    // Standard error kept from a failed program passes through this first.
    // It panics on a marker, so a test can see that a broken hook costs nothing but the tail.
    definition.redact(|text| {
        assert!(!text.contains("breaks redact"), "the redact hook breaks on purpose");
        text.replace("hunter2", "[redacted]")
    });
    definition
}
