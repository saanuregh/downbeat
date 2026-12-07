//! Two tasks with the same name are refused by `check`. A separate test binary, because tasks
//! register for the whole binary they are compiled into.

use downbeat::prelude::*;

#[task]
async fn report(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(name = "report")]
async fn report_again(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn reports(pipeline: &mut Pipeline) {
    pipeline.task(report);
    pipeline.task(report_again);
}

#[test]
fn two_tasks_with_the_same_name_are_refused() {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("reports", reports);
    let problems = downbeat::testing::check(definition).unwrap_err();
    assert!(
        problems.lines().iter().any(|problem| problem.starts_with("report: two tasks in this binary have this name")),
        "{problems}"
    );
}
