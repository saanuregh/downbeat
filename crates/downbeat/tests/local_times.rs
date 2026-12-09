//! A task's `dates` rule can give `.from` and `.until` a local date-time, which the engine reads in
//! the definition's zone.

use downbeat::prelude::*;

/// Every date opens at 18:00 and closes at 17:00 local time, before it opens.
fn closes_before_it_opens(date: NaiveDate) -> DateIs {
    DateIs::open().from(date.and_time(time!("18:00"))).until(date.and_time(time!("17:00")))
}

#[task]
async fn local_window(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
    definition.pipeline("local", |pipeline| {
        pipeline.task(local_window).dates(closes_before_it_opens).schedule(daily_at([time!("09:00")]));
    });
    definition
}

#[test]
fn a_local_time_in_a_dates_rule_is_read_in_the_definition_s_zone() {
    let problems = downbeat::testing::check(definition()).unwrap_err().lines().to_vec();
    let line = problems.iter().find(|problem| problem.starts_with("local_window: ")).expect("a problem");
    assert!(line.contains("an until, ") && line.contains(" 11:30:00 UTC, before its from, "), "{line}");
    assert!(line.contains(" 12:30:00 UTC, so every run"), "{line}");
}
