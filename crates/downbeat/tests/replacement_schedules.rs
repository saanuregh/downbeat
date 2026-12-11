//! A replacement schedule, `.instead_on(rule, schedules)` on a pipeline entry: on the dates a named
//! rule is true for, the replacement's schedules run and the schedules the entry adds with
//! `.schedule` make no run, with a reason that names both. The test kit, `check` and `day` show it,
//! and `check` refuses each way of writing one that would not do what it says.

use chrono::Datelike as _;
use downbeat::prelude::*;
use downbeat::testing::{Firing, Schedules};

#[task]
async fn archive_quotes(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn clear_quotes(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Two evening sessions in November 2026: a Monday and a Thursday.
fn late_close_days(date: NaiveDate) -> bool {
    [downbeat::date!("2026-11-09"), downbeat::date!("2026-11-12")].contains(&date)
}

/// A Sunday session.
fn sunday_sessions(date: NaiveDate) -> bool {
    date == downbeat::date!("2026-11-08")
}

fn weekdays(date: NaiveDate) -> bool {
    !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

fn quotes(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")).unless_already_done())
        .instead_on(late_close_days, daily_at(time!("20:25")).unless_already_done());
    pipeline
        .task(clear_quotes)
        .schedule(daily_at(time!("19:05")).on(weekdays))
        .instead_on(
            late_close_days,
            [daily_at(time!("21:45")), daily_at(time!("23:00")).named("clear_quotes_again_late")],
        )
        .instead_on(sunday_sessions, daily_at(time!("22:00")));
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
    definition.pipeline("quotes", quotes);
    definition
}

/// Each firing on `date` as `<time> <schedule>: runs` or `: <reason>`.
fn day(date: NaiveDate) -> Vec<String> {
    let schedules = Schedules::of(definition()).unwrap();
    let line = |firing: Firing| {
        let what = firing.skipped.unwrap_or_else(|| format!("runs for {}", firing.for_date.unwrap()));
        format!("{} {}: {what}", firing.occurrence.local().format("%H:%M"), firing.schedule)
    };
    schedules.day(date).unwrap().into_iter().map(line).collect()
}

#[test]
fn on_a_replaced_date_the_replacement_runs_and_the_schedule_names_it() {
    assert_eq!(
        day(downbeat::date!("2026-11-09")),
        [
            "17:00 archive_quotes: 2026-11-09 is one of late_close_days: archive_quotes_on_late_close_days runs instead",
            "19:05 clear_quotes: 2026-11-09 is one of late_close_days: clear_quotes_on_late_close_days and clear_quotes_again_late run instead",
            "20:25 archive_quotes_on_late_close_days: runs for 2026-11-09",
            "21:45 clear_quotes_on_late_close_days: runs for 2026-11-09",
            "22:00 clear_quotes_on_sunday_sessions: 2026-11-09 is not one of sunday_sessions",
            "23:00 clear_quotes_again_late: runs for 2026-11-09",
        ]
    );
}

#[test]
fn on_any_other_date_the_schedule_runs_and_the_replacement_does_not() {
    assert_eq!(
        day(downbeat::date!("2026-11-10")),
        [
            "17:00 archive_quotes: runs for 2026-11-10",
            "19:05 clear_quotes: runs for 2026-11-10",
            "20:25 archive_quotes_on_late_close_days: 2026-11-10 is not one of late_close_days",
            "21:45 clear_quotes_on_late_close_days: 2026-11-10 is not one of late_close_days",
            "22:00 clear_quotes_on_sunday_sessions: 2026-11-10 is not one of sunday_sessions",
            "23:00 clear_quotes_again_late: 2026-11-10 is not one of late_close_days",
        ]
    );
}

#[test]
fn a_schedule_s_own_on_rule_is_asked_before_its_replacements() {
    let sunday = day(downbeat::date!("2026-11-08"));
    assert!(sunday.contains(&"19:05 clear_quotes: 2026-11-08 is not one of weekdays".to_owned()), "{sunday:#?}");
    assert!(sunday.contains(&"22:00 clear_quotes_on_sunday_sessions: runs for 2026-11-08".to_owned()), "{sunday:#?}");
}

#[test]
fn check_and_day_describe_both_schedules() {
    let checked = downbeat::testing::check(definition()).unwrap();
    for line in [
        "    schedule: Asia/Kolkata daily at 17:00, unless already done, except on late_close_days\n",
        "    schedule (archive_quotes_on_late_close_days): Asia/Kolkata daily at 20:25, instead on late_close_days, unless already done\n",
        "    schedule: Asia/Kolkata daily at 19:05, on weekdays, except on late_close_days or sunday_sessions\n",
        "    schedule (clear_quotes_again_late): Asia/Kolkata daily at 23:00, instead on late_close_days\n",
    ] {
        assert!(checked.pipelines.contains(line), "{line:?} in {}", checked.pipelines);
    }
}

fn problems_of(pipeline: fn(&mut Pipeline)) -> Vec<String> {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("p", pipeline);
    downbeat::testing::check(definition).map_or_else(|problems| problems.lines().to_vec(), |_| Vec::new())
}

fn assert_reported(problems: &[String], expected: &str) {
    assert!(problems.iter().any(|problem| problem.starts_with(expected)), "missing {expected:?} in {problems:#?}");
}

/// Names `clear_quotes` too, so the binary's other task is not reported as named nowhere.
fn and_clear_quotes(pipeline: &mut Pipeline) {
    pipeline.task(clear_quotes).schedule(daily_at(time!("19:05")));
}

fn adds_no_schedule(pipeline: &mut Pipeline) {
    let none: Option<Schedule<()>> = None;
    pipeline.task(archive_quotes).schedule(daily_at(time!("17:00"))).instead_on(late_close_days, none);
    and_clear_quotes(pipeline);
}

fn replaces_nothing(pipeline: &mut Pipeline) {
    pipeline.task(archive_quotes).instead_on(late_close_days, daily_at(time!("20:25")));
    and_clear_quotes(pipeline);
}

fn replacement_with_its_own_on(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")))
        .instead_on(late_close_days, daily_at(time!("20:25")).on(weekdays));
    and_clear_quotes(pipeline);
}

fn rule_as_a_closure(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")))
        .instead_on(|date: NaiveDate| late_close_days(date), daily_at(time!("20:25")));
    and_clear_quotes(pipeline);
}

fn two_unnamed_under_one_rule(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")))
        .instead_on(late_close_days, [daily_at(time!("20:25")), daily_at(time!("21:25"))]);
    and_clear_quotes(pipeline);
}

#[test]
fn check_refuses_each_replacement_that_would_not_do_what_it_says() {
    assert_reported(
        &problems_of(adds_no_schedule),
        "archive_quotes: its .instead_on(late_close_days, …) adds no schedule",
    );
    assert_reported(
        &problems_of(replaces_nothing),
        "archive_quotes: its .instead_on(late_close_days, …) replaces nothing",
    );
    assert_reported(
        &problems_of(replacement_with_its_own_on),
        "archive_quotes_on_late_close_days: a replacement schedule runs on the dates of its .instead_on rule late_close_days, so it cannot have an .on rule",
    );
    assert_reported(
        &problems_of(rule_as_a_closure),
        "archive_quotes: its .instead_on rule is a closure; write it as a named function",
    );
    assert_reported(
        &problems_of(two_unnamed_under_one_rule),
        "archive_quotes: a second schedule under .instead_on(late_close_days, …) needs a name",
    );
    assert!(problems_of(quotes).is_empty(), "{:#?}", problems_of(quotes));
}

fn on_sundays(date: NaiveDate) -> bool {
    date.weekday() == Weekday::Sun
}

fn on_weekends(date: NaiveDate) -> bool {
    matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

fn two_rules_true_on_sundays(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")))
        .instead_on(on_sundays, daily_at(time!("20:25")))
        .instead_on(on_weekends, daily_at(time!("21:25")));
    and_clear_quotes(pipeline);
}

#[test]
fn both_replacements_run_when_two_rules_are_true_and_check_refuses_it() {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("p", two_rules_true_on_sundays);
    let schedules = Schedules::of(definition).unwrap();
    let sunday = downbeat::date!("2026-11-08");
    let runs: Vec<String> = schedules
        .day(sunday)
        .unwrap()
        .into_iter()
        .filter(|firing| firing.task == "archive_quotes" && firing.skipped.is_none())
        .map(|firing| firing.schedule)
        .collect();
    assert_eq!(runs, ["archive_quotes_on_on_sundays", "archive_quotes_on_on_weekends"]);

    let problems = problems_of(two_rules_true_on_sundays);
    assert_reported(&problems, "archive_quotes: on ");
    let problem = problems.iter().find(|problem| problem.starts_with("archive_quotes: on ")).unwrap();
    assert!(problem.contains("its .instead_on rules on_sundays and on_weekends are both true"), "{problem}");
}
