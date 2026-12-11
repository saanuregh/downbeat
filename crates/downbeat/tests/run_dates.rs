//! A schedule picks its run's date from the task's own `dates` rule with `.for_previous_date()` or
//! `.for_latest_date()`, and `check` refuses a picker on a task without a `dates` rule.

use downbeat::prelude::*;
use downbeat::testing::Schedules;

#[allow(clippy::needless_pass_by_value, reason = "a dates rule takes the date by value")]
fn weekdays(date: NaiveDate) -> bool {
    use chrono::Datelike as _;
    !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

/// The day before was a weekday, so each weekday runs once, the morning after.
fn after_a_weekday(date: NaiveDate) -> bool {
    date.pred_opt().is_some_and(weekdays)
}

#[task]
async fn report(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

#[task]
async fn loose(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn picks(pipeline: &mut Pipeline) {
    pipeline.task(report).dates(weekdays).schedule([
        daily_at(time!("07:00")).named("before").for_previous_date(),
        daily_at(time!("21:00")).named("up_to").for_latest_date(),
        daily_at(time!("06:00")).named("day_before").on(after_a_weekday).for_previous_date(),
    ]);
    pipeline.task(loose).schedule(daily_at(time!("05:00")).for_previous_date());
}

fn without_dates(pipeline: &mut Pipeline) {
    pipeline.task(report).dates(weekdays);
    pipeline.task(loose).schedule(daily_at(time!("05:00")).for_latest_date());
}

fn definition(pipeline: fn(&mut Pipeline)) -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("p", pipeline);
    definition
}

/// Each firing of `schedule` on `date`: the date its run is for, or why it has no run.
fn firing(schedules: &Schedules, schedule: &str, date: NaiveDate) -> Result<NaiveDate, String> {
    let firings = schedules.day(date).unwrap();
    let firing = firings.iter().find(|firing| firing.schedule == schedule).unwrap();
    match (&firing.skipped, firing.for_date) {
        (None, Some(for_date)) => Ok(for_date),
        (skipped, _) => Err(skipped.clone().unwrap_or_default()),
    }
}

#[test]
fn a_picker_picks_the_run_s_date_from_the_task_s_dates_rule() {
    let schedules = Schedules::of(definition(picks)).unwrap();
    let (friday, saturday, sunday, monday, tuesday) =
        (date!("2030-01-04"), date!("2030-01-05"), date!("2030-01-06"), date!("2030-01-07"), date!("2030-01-08"));
    assert_eq!(firing(&schedules, "before", monday), Ok(friday), "the latest date before Monday");
    assert_eq!(firing(&schedules, "before", tuesday), Ok(monday));
    assert_eq!(firing(&schedules, "up_to", saturday), Ok(friday), "a day off runs for the last date");
    assert_eq!(firing(&schedules, "up_to", monday), Ok(monday), "its own date when it is one");
    assert_eq!(firing(&schedules, "day_before", saturday), Ok(friday), "a day off still fires for the day before");
    assert_eq!(firing(&schedules, "day_before", sunday), Err("2030-01-06 is not one of after_a_weekday".to_owned()));
    assert!(firing(&schedules, "day_before", monday).is_err(), "Sunday was not one of its dates");
    assert_eq!(firing(&schedules, "loose", monday), Ok(sunday), "without .dates, .for_previous_date() picks yesterday");
}

#[test]
fn check_refuses_latest_date_picker_without_a_dates_rule() {
    let problems = downbeat::testing::check(definition(without_dates)).unwrap_err().lines().to_vec();
    assert!(
        problems
            .iter()
            .any(|problem| problem.starts_with("loose: ") && problem.contains(".for_latest_date() needs a dates rule")),
        "{problems:#?}"
    );
}
