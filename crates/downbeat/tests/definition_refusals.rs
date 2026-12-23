//! A definition with problems is refused by `run-once` and by `InAppClient::connect`, not only by
//! `check` and the roles.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use downbeat::prelude::*;

/// One flag per test, set when `marks` runs with that index.
static MARKED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

#[task]
async fn marks(_run: Run, index: u32) -> TaskResult<()> {
    MARKED[index as usize].store(true, Ordering::SeqCst);
    Ok(())
}

#[task]
async fn needs_itself(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn in_zone(zone: &str) -> Definition {
    let mut definition = Definition::new(zone);
    definition = definition.pipeline("all", |pipeline| {
        pipeline.task(marks);
        pipeline.task(needs_itself);
    });
    definition
}

fn sound() -> Definition {
    in_zone("UTC")
}

/// `needs_itself` needs itself, which can never be met.
fn broken() -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("all", |pipeline| {
        pipeline.task(marks);
        pipeline.task(needs_itself).needs(needs_itself.done_within(1.hours()));
    });
    definition
}

fn run_once(definition: fn() -> Definition, index: u32) -> ExitCode {
    let input = index.to_string();
    downbeat::run_as(["app", "run-once", "marks", "--input", &input], definition)
}

#[test]
fn run_once_refuses_a_definition_with_problems_without_calling_the_task() {
    assert_eq!(run_once(broken, 0), ExitCode::FAILURE);
    assert!(!MARKED[0].load(Ordering::SeqCst), "the task ran under a definition with problems");
}

#[test]
fn run_once_calls_the_task_under_a_sound_definition() {
    assert_eq!(run_once(sound, 1), ExitCode::SUCCESS);
    assert!(MARKED[1].load(Ordering::SeqCst));
}

/// Nothing listens on port 1, so a connection that gets as far as the database fails there.
const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/nothing";

#[tokio::test]
async fn in_app_client_refuses_a_definition_with_problems() {
    let error = downbeat::InAppClient::connect(broken, NO_DATABASE).await.unwrap_err();
    let downbeat::Error::Definition { problems } = &error else { panic!("not a definition error: {error}") };
    assert!(
        problems.iter().any(|problem| problem.contains("needs_itself")),
        "the problem names the task: {problems:?}"
    );
    let message = error.to_string();
    assert!(message.contains("the definition has problems"), "{message}");
}

#[tokio::test]
async fn in_app_client_gets_past_a_sound_definition() {
    let error = downbeat::InAppClient::connect(sound, NO_DATABASE).await.unwrap_err();
    assert!(matches!(error, downbeat::Error::Database(_)), "{error}");
}

#[test]
fn check_refuses_a_need_within_no_time() {
    let definition = Definition::new("UTC").pipeline("all", |pipeline: &mut Pipeline| {
        pipeline.task(needs_itself);
        pipeline.task(marks).needs(needs_itself.done_within(0.seconds()));
    });
    let problems = downbeat::testing::check(definition).unwrap_err();
    assert_eq!(problems.lines(), ["marks: it needs needs_itself done within 0s, which is never true"]);
}

#[test]
fn check_refuses_unknown_iana_zones() {
    for zone in ["Mars/Olympus_Mons", "Etc/Unknown"] {
        let problems = downbeat::testing::check(in_zone(zone)).unwrap_err();
        assert_eq!(problems.lines().len(), 1, "{zone}: {problems}");
        assert!(problems.lines()[0].starts_with("zone:") && problems.lines()[0].contains(zone), "{zone}: {problems}");
    }
}
