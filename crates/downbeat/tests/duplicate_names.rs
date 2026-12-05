//! Two jobs with the same name are refused by `check`. A separate test binary, because jobs
//! register for the whole binary they are compiled into.

use downbeat::prelude::*;

#[job]
async fn report(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(name = "report")]
async fn report_again(_run: Run) -> JobResult<()> {
    Ok(())
}

fn reports(pipeline: &mut Pipeline) {
    pipeline.job(report);
    pipeline.job(report_again);
}

#[test]
fn two_jobs_with_the_same_name_are_refused() {
    let mut definition = Definition::new();
    definition.zone("UTC");
    definition.pipeline("reports", reports);
    let problems = downbeat::testing::check_problems(definition).unwrap_err();
    assert!(
        problems.lines().iter().any(|problem| problem.starts_with("report: two jobs in this binary have this name")),
        "{problems}"
    );
}
