//! A task's time functions can give a local date-time, which the engine reads in the definition's
//! zone.

use downbeat::prelude::*;

/// Every date opens at 18:00 local time.
fn opens_at_six_pm(date: Date) -> civil::DateTime {
    date.to_datetime(time!("18:00"))
}

/// Every date closes at 17:00 local time, before it opens.
fn closes_at_five_pm(date: Date) -> civil::DateTime {
    date.to_datetime(time!("17:00"))
}

#[task]
async fn local_window(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn definition() -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition = definition.pipeline("local", |pipeline| {
        pipeline
            .task(local_window)
            .not_before(opens_at_six_pm)
            .start_by(closes_at_five_pm)
            .schedule(daily_at(time!("09:00")));
    });
    definition
}

#[test]
fn a_local_time_from_a_time_function_is_read_in_the_definition_s_zone() {
    let problems = downbeat::testing::check(definition()).unwrap_err().lines().to_vec();
    let line = problems.iter().find(|problem| problem.starts_with("local_window: ")).expect("a problem");
    assert!(
        line.contains("start_by closes_at_five_pm, ") && line.contains("T11:30:00Z, is not after its not_before "),
        "{line}"
    );
    assert!(line.contains("T12:30:00Z, so every run"), "{line}");
}
