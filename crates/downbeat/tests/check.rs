//! `check` rejects every kind of mistake the compiler cannot catch, naming the task and the fix.

use downbeat::prelude::*;

#[task]
async fn first(_run: Run, _nothing: ()) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn second(_run: Run) -> TaskResult<u32> {
    Ok(2)
}

#[task]
async fn needs_both(_run: Run, (a, b): (u32, u32)) -> TaskResult<()> {
    let _ = (a, b);
    Ok(())
}

#[task]
async fn loop_a(_run: Run, n: u32) -> TaskResult<u32> {
    Ok(n)
}

#[task]
async fn loop_b(_run: Run, n: u32) -> TaskResult<u32> {
    Ok(n)
}

#[task]
async fn waits_on_itself(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn forgotten(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn open_days(_date: NaiveDate) -> bool {
    true
}

fn broken(pipeline: &mut Pipeline) {
    pipeline.task(first).schedule(daily_at(time!("07:00")));
    pipeline.task(second).schedule(every(1.hours()));
    pipeline.task(needs_both).after((first, second).map(|both: (u32, u32)| both));
    pipeline.task(loop_a).after(loop_b);
    pipeline.task(loop_b).after(loop_a);
    pipeline.task(waits_on_itself).needs(waits_on_itself.done_within(1.hours()));
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("broken", broken);
    definition
}

#[test]
fn check_names_each_problem_and_its_fix() {
    let problems = downbeat::testing::check(definition()).unwrap_err();
    let problems = problems.lines();
    let expect = [
        "needs_both: its .map function after first and second is a closure; write it as a named function",
        "needs_both: its parents can never end in the same chain",
        "loop_a: its links form a cycle",
        "forgotten: no pipeline names this task",
        "waits_on_itself: a task cannot need itself",
    ];
    for expected in expect {
        assert!(problems.iter().any(|problem| problem.starts_with(expected)), "missing {expected:?} in {problems:#?}");
    }
}

#[test]
fn check_refuses_shutdown_timings_that_cannot_fit_in_the_stop_window() {
    let settings = downbeat::Settings {
        time_to_stop: std::time::Duration::from_secs(25),
        stop_within: std::time::Duration::from_secs(30),
        ..downbeat::Settings::DEFAULT
    };
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.settings(settings);
    let problems = downbeat::testing::check(definition).unwrap_err();
    let problems = problems.lines();
    assert!(
        problems.iter().any(|problem| problem.starts_with("settings:") && problem.contains("stop_within")),
        "{problems:#?}"
    );
}

#[task]
async fn undated(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn undated_with_dates(pipeline: &mut Pipeline) {
    pipeline.task(undated).dates(open_days).schedule(daily_at(time!("07:00")));
}

#[test]
fn a_task_that_does_not_read_its_date_may_have_a_dates_rule() {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("undated", undated_with_dates);
    let problems = downbeat::testing::check(definition).unwrap_err();
    let problems = problems.lines();
    assert!(!problems.iter().any(|problem| problem.starts_with("undated:")), "{problems:#?}");
}
