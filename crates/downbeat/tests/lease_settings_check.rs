//! `check` reports settings a lease or a loop cannot work with: a lease shorter than two heartbeats,
//! and a zero poll or heartbeat.

use std::time::Duration;

use downbeat::Settings;
use downbeat::prelude::*;

#[task]
async fn plain(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn tasks(pipeline: &mut Pipeline) {
    pipeline.task(plain);
}

fn definition(settings: Settings) -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.settings(settings);
    definition = definition.pipeline("tasks", tasks);
    definition
}

#[test]
fn a_lease_shorter_than_two_heartbeats_is_reported() {
    let settings = Settings { heartbeat: Duration::from_secs(10), lease: Duration::from_secs(15), ..Settings::DEFAULT };
    let problems = downbeat::testing::check(definition(settings)).unwrap_err();
    assert_eq!(problems.lines().len(), 1, "{problems}");
    assert!(problems.lines()[0].contains("two heartbeats"), "{problems}");
}

#[test]
fn a_lease_of_exactly_two_heartbeats_is_sound() {
    let settings = Settings { heartbeat: Duration::from_secs(10), lease: Duration::from_secs(20), ..Settings::DEFAULT };
    assert!(downbeat::testing::check(definition(settings)).is_ok());
}

#[test]
fn a_zero_poll_or_heartbeat_is_reported() {
    let problems =
        downbeat::testing::check(definition(Settings { poll: Duration::ZERO, ..Settings::DEFAULT })).unwrap_err();
    assert!(problems.lines().iter().any(|problem| problem.contains("poll must be more than zero")), "{problems}");
    let zero = Settings { heartbeat: Duration::ZERO, ..Settings::DEFAULT };
    let problems = downbeat::testing::check(definition(zero)).unwrap_err();
    assert!(problems.lines().iter().any(|problem| problem.contains("heartbeat must be more than zero")), "{problems}");
    let zero_stop = Settings { time_to_stop: Duration::ZERO, ..Settings::DEFAULT };
    let problems = downbeat::testing::check(definition(zero_stop)).unwrap_err();
    assert!(
        problems.lines().iter().any(|problem| problem.contains("time_to_stop must be more than zero")),
        "{problems}"
    );
}

#[test]
fn extreme_durations_in_settings_report_problems_without_overflow_panics() {
    let huge_heartbeat = Settings { heartbeat: Duration::MAX, lease: Duration::MAX, ..Settings::DEFAULT };
    let problems = downbeat::testing::check(definition(huge_heartbeat)).unwrap_err();
    assert!(problems.lines().iter().any(|problem| problem.contains("two heartbeats")), "{problems}");

    let huge_stop = Settings { time_to_stop: Duration::MAX, shutdown_within: Duration::MAX, ..Settings::DEFAULT };
    let problems = downbeat::testing::check(definition(huge_stop)).unwrap_err();
    assert!(problems.lines().iter().any(|problem| problem.contains("shutdown_within")), "{problems}");
}
