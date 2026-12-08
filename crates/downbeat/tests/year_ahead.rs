//! `check`'s year-ahead pass calls every schedule's rule and every `dates` rule over the year from
//! today, and reports a rule that panics, a delay that reaches the next occurrence, a schedule
//! input its task does not accept and a date whose `from` is after its `until`. Building a definition, as every role does, never runs the pass.

use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// Panics on Sundays, which the year pass reaches within a week.
fn panics_on_sundays(date: NaiveDate) -> DateIs {
    assert!(chrono::Datelike::weekday(&date) != Weekday::Sun, "no dates rule on Sundays");
    DateIs::open()
}

/// Every date opens at 18:00 and closes at 17:00, before it opens.
fn closes_before_it_opens(date: NaiveDate) -> DateIs {
    let at = |hour| date.and_hms_opt(hour, 0, 0).unwrap_or_default().and_utc();
    DateIs::open().from(at(18)).until(at(17))
}

/// Opens at 09:00 and closes at 17:00.
fn office_hours(date: NaiveDate) -> DateIs {
    let at = |hour| date.and_hms_opt(hour, 0, 0).unwrap_or_default().and_utc();
    DateIs::open().from(at(9)).until(at(17))
}

#[allow(clippy::trivially_copy_pass_by_ref)] // An accepts rule takes the input by reference.
fn positive(amount: &i32) -> bool {
    *amount > 0
}

#[task]
async fn rule_panics(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn dates_panic(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn delayed_too_long(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn window_backwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn window_forwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn takes_an_amount(_run: Run, amount: i32) -> TaskResult<()> {
    let _ = amount;
    Ok(())
}

fn troubles(pipeline: &mut Pipeline) {
    pipeline.task(rule_panics).schedule(daily_at([time!("09:00")]).decide(|o| {
        assert!(o.weekday() != Weekday::Sat, "no rule on Saturdays");
        Fire::run()
    }));
    pipeline.task(dates_panic).dates(panics_on_sundays).schedule(daily_at([time!("09:00")]));
    pipeline
        .task(delayed_too_long)
        .schedule(daily_at([time!("09:00"), time!("10:00")]).decide(|_| Fire::run().delayed(1.hours())))
        .schedule(every(30.minutes()).named("every_delayed_ok").decide(|_| Fire::run().delayed(29.minutes())));
    pipeline.task(window_backwards).dates(closes_before_it_opens).schedule(daily_at([time!("09:00")]));
    pipeline.task(window_forwards).dates(office_hours).schedule(daily_at([time!("09:00")]));
    pipeline
        .task(takes_an_amount)
        .accepts(positive)
        .schedule(daily_at([time!("09:00")]).input(-5))
        .schedule(daily_at([time!("09:00")]).input(5).named("a_good_amount"));
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Europe::London);
    definition.pipeline("troubles", troubles);
    definition
}

fn problems() -> Vec<String> {
    downbeat::testing::check(definition()).unwrap_err().lines().to_vec()
}

fn has(problems: &[String], start: &str, part: &str) -> bool {
    problems.iter().any(|problem| problem.starts_with(start) && problem.contains(part))
}

#[test]
fn the_year_pass_reports_a_rule_that_panics_with_the_date() {
    let problems = problems();
    assert!(has(&problems, "rule_panics: ", "no rule on Saturdays"), "{problems:#?}");
    let line = problems.iter().find(|problem| problem.starts_with("rule_panics: ")).unwrap();
    let date = line.split_whitespace().find_map(|word| word.trim_matches(',').parse::<NaiveDate>().ok()).unwrap();
    assert_eq!(chrono::Datelike::weekday(&date), Weekday::Sat, "{line}");
    assert!(has(&problems, "dates_panic: ", "no dates rule on Sundays"), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_delay_that_reaches_the_next_occurrence() {
    let problems = problems();
    assert!(has(&problems, "delayed_too_long: ", "delay"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("every_delayed_ok")), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_schedule_input_the_task_does_not_accept() {
    let problems = problems();
    assert!(has(&problems, "takes_an_amount: ", "positive"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("a_good_amount")), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_date_that_closes_before_it_opens() {
    let problems = problems();
    assert!(has(&problems, "window_backwards: ", "closes_before_it_opens"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("window_forwards")), "{problems:#?}");
}

#[test]
fn building_the_definition_never_runs_the_year_pass() {
    let schedules = Schedules::of(definition()).unwrap();
    assert!(schedules.names().contains(&"rule_panics".to_owned()));
}
