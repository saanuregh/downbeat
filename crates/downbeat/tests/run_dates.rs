//! A schedule picks its run's date from the task's own `dates` rule with `.runs_for(…)`, and
//! `check` refuses or warns where a schedule's date and its task's rule can disagree.

use downbeat::prelude::*;
use downbeat::testing::Schedules;

#[allow(clippy::needless_pass_by_value, reason = "a dates rule takes the date by value")]
fn weekdays(date: NaiveDate) -> DateIs {
    use chrono::Datelike as _;
    DateIs::open_if(!matches!(date.weekday(), Weekday::Sat | Weekday::Sun), "the weekend")
}

/// The day before, for a task with no `dates` rule: a calendar kept only in the schedule.
fn the_day_before(occurrence: &Occurrence) -> Fire<Dated> {
    Fire::run().for_date(occurrence.date().pred_opt().unwrap_or(occurrence.date()))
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

#[task]
async fn clash(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn picks(pipeline: &mut Pipeline) {
    pipeline.task(report).dates(weekdays).schedules([
        daily_at([time!("07:00")]).named("before").runs_for(RunDate::LatestBefore),
        daily_at([time!("21:00")]).named("up_to").runs_for(RunDate::LatestUpTo),
        daily_at([time!("06:00")]).named("day_before").runs_for(RunDate::DayBeforeIfOpen),
    ]);
    pipeline.task(loose).schedule(daily_at([time!("05:00")]).decide(the_day_before));
    pipeline.task(clash).dates(weekdays).schedule(daily_at([time!("05:00")]));
}

fn without_dates(pipeline: &mut Pipeline) {
    pipeline.task(report).dates(weekdays);
    pipeline.task(loose).schedule(daily_at([time!("05:00")]).runs_for(RunDate::LatestBefore));
    pipeline.task(clash).dates(weekdays);
}

fn beside_for_date(pipeline: &mut Pipeline) {
    pipeline.task(report).dates(weekdays);
    pipeline.task(loose);
    pipeline
        .task(clash)
        .dates(weekdays)
        .schedule(daily_at([time!("05:00")]).runs_for(RunDate::LatestBefore).decide(the_day_before));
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
fn runs_for_picks_the_run_s_date_from_the_task_s_dates_rule() {
    let schedules = Schedules::of(definition(picks)).unwrap();
    let (friday, saturday, sunday, monday, tuesday) =
        (date!("2030-01-04"), date!("2030-01-05"), date!("2030-01-06"), date!("2030-01-07"), date!("2030-01-08"));
    assert_eq!(firing(&schedules, "before", monday), Ok(friday), "the latest date before Monday");
    assert_eq!(firing(&schedules, "before", tuesday), Ok(monday));
    assert_eq!(firing(&schedules, "up_to", saturday), Ok(friday), "a day off runs for the last date");
    assert_eq!(firing(&schedules, "up_to", monday), Ok(monday), "its own date when it is one");
    assert_eq!(firing(&schedules, "day_before", saturday), Ok(friday), "a day off still fires for the day before");
    let skipped = firing(&schedules, "day_before", sunday).unwrap_err();
    assert!(skipped.contains("2030-01-05") && skipped.contains("the weekend"), "{skipped}");
    assert!(firing(&schedules, "day_before", monday).is_err(), "Sunday was not one of its dates");
}

#[test]
fn check_warns_when_a_schedule_picks_dates_for_a_task_without_a_dates_rule() {
    let checked = downbeat::testing::check(definition(picks)).unwrap();
    let warning = checked.warnings.iter().find(|warning| warning.starts_with("loose: ")).unwrap();
    assert!(warning.contains("no dates rule") && warning.contains(".runs_for"), "{warning}");
    assert!(!checked.warnings.iter().any(|warning| warning.starts_with("before")), "{:?}", checked.warnings);
}

#[test]
fn check_refuses_runs_for_without_a_dates_rule_or_beside_a_rule_s_for_date() {
    let problems = |pipeline| downbeat::testing::check(definition(pipeline)).unwrap_err().lines().to_vec();
    let without = problems(without_dates);
    assert!(
        without.iter().any(|problem| problem.starts_with("loose: ") && problem.contains("runs_for needs a dates rule")),
        "{without:#?}"
    );
    let beside = problems(beside_for_date);
    assert!(
        beside.iter().any(|problem| problem.starts_with("clash: ") && problem.contains(".for_date")),
        "{beside:#?}"
    );
}
