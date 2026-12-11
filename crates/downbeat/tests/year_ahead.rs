//! `check`'s year-ahead pass calls every schedule's `.on` rule and every task's `dates` rule and time
//! functions over the year from today, and reports a rule or time function that panics, a schedule
//! input its task does not accept, a date whose `start_by` is not after its `not_before`, and a date
//! whose `finish_by` leaves less than one call of the task after its `not_before`, whether the entry
//! or the schedule sets the latest start, and a daily time past the latest start, or whose run's
//! `start_within` ends before its `not_before`, on every date it fires. A task no
//! schedule starts has its `dates` rule and time functions called for each day of the year too,
//! leaving out those that read the input, which only a schedule knows. Building a definition, as
//! every role does, never runs the pass.

use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// Panics on Sundays, which the year pass reaches within a week.
fn panics_on_sundays(date: NaiveDate) -> bool {
    assert!(chrono::Datelike::weekday(&date) != Weekday::Sun, "no dates rule on Sundays");
    true
}

/// Panics on Saturdays, which the year pass reaches within a week.
fn panics_on_saturdays(date: NaiveDate) -> bool {
    assert!(chrono::Datelike::weekday(&date) != Weekday::Sat, "no rule on Saturdays");
    true
}

/// Every date opens at 18:00.
fn opens_at_six_pm(date: NaiveDate) -> chrono::DateTime<chrono::Utc> {
    date.and_time(time!("18:00")).and_utc()
}

/// Every date closes at 17:00, before `opens_at_six_pm`.
fn closes_at_five_pm(date: NaiveDate) -> chrono::DateTime<chrono::Utc> {
    date.and_time(time!("17:00")).and_utc()
}

/// Opens at 09:00.
fn opens_at_nine(date: NaiveDate) -> chrono::DateTime<chrono::Utc> {
    date.and_time(time!("09:00")).and_utc()
}

/// Panics on Sundays, which the year pass reaches within a week.
fn opens_at_nine_but_not_on_sundays(date: NaiveDate) -> chrono::DateTime<chrono::Utc> {
    assert!(chrono::Datelike::weekday(&date) != Weekday::Sun, "no time on Sundays");
    opens_at_nine(date)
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
async fn window_backwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn window_forwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn time_panics(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `window_forwards`, with no schedule of its own.
#[task]
async fn follower_dates_panic(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Started only by hand.
#[task]
async fn by_hand_backwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Started only by hand, with a dates rule that reads its input, which the pass cannot know.
#[task]
async fn by_hand_with_input(_run: Run, amount: i32) -> TaskResult<()> {
    let _ = amount;
    Ok(())
}

#[allow(clippy::trivially_copy_pass_by_ref)] // A dates rule takes the input by reference.
fn panics_on_its_input(_date: NaiveDate, _amount: &i32) -> bool {
    panic!("the pass cannot know the input")
}

#[task]
async fn takes_an_amount(_run: Run, amount: i32) -> TaskResult<()> {
    let _ = amount;
    Ok(())
}

fn troubles(pipeline: &mut Pipeline) {
    pipeline.task(rule_panics).schedule(daily_at(time!("09:00")).on(panics_on_saturdays));
    pipeline.task(dates_panic).dates(panics_on_sundays).schedule(daily_at(time!("09:00")));
    pipeline
        .task(window_backwards)
        .not_before(opens_at_six_pm)
        .start_by(closes_at_five_pm)
        .schedule(daily_at(time!("09:00")));
    pipeline
        .task(window_forwards)
        .not_before(opens_at_nine)
        .start_by(closes_at_five_pm)
        .schedule(daily_at(time!("09:00")));
    pipeline.task(time_panics).not_before(opens_at_nine_but_not_on_sundays).schedule(daily_at(time!("09:00")));
    pipeline
        .task(takes_an_amount)
        .accepts(positive)
        .schedule(daily_at(time!("09:00")).with_input(-5))
        .schedule(daily_at(time!("09:00")).with_input(5).named("a_good_amount"));
    pipeline.task(follower_dates_panic).dates(panics_on_sundays).after(window_forwards);
    pipeline.task(by_hand_backwards).not_before(opens_at_six_pm).start_by(closes_at_five_pm);
    pipeline.task(by_hand_with_input).dates(panics_on_its_input);
    pipeline.task(needs_an_hour).not_before(six_pm_local).finish_by(half_past_six_local).timeout(1.hours());
    pipeline.task(needs_ten_minutes).not_before(six_pm_local).finish_by(half_past_six_local).timeout(10.minutes());
    pipeline
        .task(confirms_too_late)
        .schedule(daily_at([time!("09:00"), time!("19:00")]).named("bucket_check").start_by(closes_at_five_pm));
    pipeline.task(entry_closes_first).start_by(closes_at_five_pm).schedule(daily_at(time!("19:00")));
    pipeline
        .task(schedule_window_backwards)
        .not_before(opens_at_six_pm)
        .schedule(daily_at(time!("09:00")).named("backwards_by_schedule").start_by(closes_at_five_pm));
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Europe::London);
    definition.pipeline("troubles", troubles);
    definition.pipeline("early", early_schedules);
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
fn the_year_pass_reports_a_schedule_input_the_task_does_not_accept() {
    let problems = problems();
    assert!(has(&problems, "takes_an_amount: ", "positive"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("a_good_amount")), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_date_whose_start_by_is_not_after_its_not_before() {
    let problems = problems();
    let line = problems.iter().find(|problem| problem.starts_with("window_backwards: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(line.contains("start_by closes_at_five_pm") && line.contains("not_before opens_at_six_pm"), "{line}");
    assert!(!problems.iter().any(|problem| problem.starts_with("window_forwards")), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_time_function_that_panics_with_the_date() {
    let problems = problems();
    assert!(has(&problems, "time_panics: ", "no time on Sundays"), "{problems:#?}");
    assert!(has(&problems, "time_panics: ", "opens_at_nine_but_not_on_sundays"), "{problems:#?}");
}

#[test]
fn the_year_pass_calls_the_dates_rule_of_a_task_no_schedule_starts() {
    let problems = problems();
    assert!(has(&problems, "follower_dates_panic: ", "no dates rule on Sundays"), "{problems:#?}");
    assert!(has(&problems, "by_hand_backwards: ", "closes_at_five_pm"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("by_hand_with_input")), "{problems:#?}");
}

#[test]
fn building_the_definition_never_runs_the_year_pass() {
    let schedules = Schedules::of(definition()).unwrap();
    assert!(schedules.names().contains(&"rule_panics".to_owned()));
}

/// 18:00 on the date, a local time in the definition's zone.
fn six_pm_local(date: NaiveDate) -> chrono::NaiveDateTime {
    date.and_time(time!("18:00"))
}

/// 18:30 on the date, a local time: half an hour after `six_pm_local`.
fn half_past_six_local(date: NaiveDate) -> chrono::NaiveDateTime {
    date.and_time(time!("18:30"))
}

#[task]
async fn needs_an_hour(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn needs_ten_minutes(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[test]
fn the_year_pass_reports_a_finish_by_too_soon_after_the_not_before_for_one_call() {
    let problems = problems();
    assert!(has(&problems, "needs_an_hour: ", "'s finish_by half_past_six_local, "), "{problems:#?}");
    assert!(has(&problems, "needs_an_hour: ", " is too soon after its not_before six_pm_local, "), "{problems:#?}");
    assert!(has(&problems, "needs_an_hour: ", ", for a call of up to 1h10s, so every run"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("needs_ten_minutes")), "ten minutes and the grace fit");
}

#[task]
async fn confirms_too_late(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn entry_closes_first(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn schedule_window_backwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[test]
fn the_year_pass_reports_a_daily_time_past_the_latest_start_on_every_date() {
    let problems = problems();
    let line = problems.iter().find(|problem| problem.starts_with("bucket_check: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(line.contains("19:00") && line.contains("start_by closes_at_five_pm"), "{line}");
    assert!(!line.contains("09:00"), "09:00 is before the latest start: {line}");
    let line = problems.iter().find(|problem| problem.starts_with("entry_closes_first: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(
        line.contains("19:00") && line.contains("start_by closes_at_five_pm"),
        "the entry's start_by counts: {line}"
    );
}

#[test]
fn the_year_pass_reports_a_schedule_s_start_by_not_after_its_task_s_not_before() {
    let problems = problems();
    let line = problems.iter().find(|problem| problem.starts_with("backwards_by_schedule: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(line.contains("start_by closes_at_five_pm") && line.contains("not_before opens_at_six_pm"), "{line}");
}

/// 16:00 on the date, a local time.
fn four_pm_local(date: NaiveDate) -> chrono::NaiveDateTime {
    date.and_time(time!("16:00"))
}

#[task]
async fn expires_while_it_waits(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn waits_within_a_day(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// 16:00, but 09:30 on Sundays, which the year pass reaches within a week.
fn four_pm_but_early_on_sundays(date: NaiveDate) -> chrono::NaiveDateTime {
    let early = chrono::Datelike::weekday(&date) == Weekday::Sun;
    date.and_time(if early { time!("09:30") } else { time!("16:00") })
}

#[task]
async fn starts_in_time_on_sundays(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn polls_before_the_open(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn early_schedules(pipeline: &mut Pipeline) {
    pipeline
        .task(expires_while_it_waits)
        .not_before(four_pm_local)
        .start_within(1.hours())
        .schedule(daily_at(time!("09:00")));
    pipeline.task(waits_within_a_day).not_before(four_pm_local).schedule(daily_at(time!("09:00")));
    pipeline
        .task(starts_in_time_on_sundays)
        .not_before(four_pm_but_early_on_sundays)
        .start_within(1.hours())
        .schedule(daily_at(time!("09:00")));
    // Its runs before the not_before wait and expire quietly after one interval; the later ones run.
    pipeline.task(polls_before_the_open).not_before(four_pm_local).schedule(every(5.minutes()));
}

#[test]
fn the_year_pass_reports_a_daily_time_whose_run_expires_while_it_waits_on_every_date() {
    let problems = problems();
    let lines: Vec<&String> =
        problems.iter().filter(|problem| problem.starts_with("expires_while_it_waits: ")).collect();
    assert_eq!(lines.len(), 1, "{problems:#?}");
    let line = lines[0];
    assert!(
        line.contains("its time 09:00")
            && line.contains("not_before four_pm_local")
            && line.contains("start_within 1h")
            && line.contains("on every date it fires"),
        "{line}"
    );
    for fine in ["waits_within_a_day", "starts_in_time_on_sundays", "polls_before_the_open"] {
        assert!(!problems.iter().any(|problem| problem.starts_with(fine)), "{fine}: {problems:#?}");
    }
}
