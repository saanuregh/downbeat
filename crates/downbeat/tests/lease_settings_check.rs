//! `check` reports settings a lease or a loop cannot work with: a lease shorter than two heartbeats,
//! and a zero poll or heartbeat.

use std::time::Duration;

use downbeat::Settings;
use downbeat::prelude::*;

#[job]
async fn plain(_run: Run) -> JobResult<()> {
    Ok(())
}

fn jobs(pipeline: &mut Pipeline) {
    pipeline.job(plain);
}

fn definition(settings: Settings) -> Definition {
    let mut definition = Definition::new();
    definition.zone("UTC");
    definition.settings(settings);
    definition.pipeline("jobs", jobs);
    definition
}

#[test]
fn a_lease_shorter_than_two_heartbeats_is_reported() {
    let settings =
        Settings { heartbeat: Duration::from_secs(10), lease: Duration::from_secs(15), ..Settings::default() };
    let problems = downbeat::testing::check_problems(definition(settings)).unwrap_err();
    assert_eq!(problems.lines().len(), 1, "{problems}");
    assert!(problems.lines()[0].contains("two heartbeats"), "{problems}");
}

#[test]
fn a_lease_of_exactly_two_heartbeats_is_sound() {
    let settings =
        Settings { heartbeat: Duration::from_secs(10), lease: Duration::from_secs(20), ..Settings::default() };
    assert_eq!(downbeat::testing::check_problems(definition(settings)), Ok(()));
}

#[test]
fn a_zero_poll_or_heartbeat_is_reported() {
    let problems =
        downbeat::testing::check_problems(definition(Settings { poll: Duration::ZERO, ..Settings::default() }))
            .unwrap_err();
    assert!(problems.lines().iter().any(|problem| problem.contains("poll must be more than zero")), "{problems}");
    let zero = Settings { heartbeat: Duration::ZERO, ..Settings::default() };
    let problems = downbeat::testing::check_problems(definition(zero)).unwrap_err();
    assert!(problems.lines().iter().any(|problem| problem.contains("heartbeat must be more than zero")), "{problems}");
}
