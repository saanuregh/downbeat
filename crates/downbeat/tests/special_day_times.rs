//! A special day's times, `Schedule::instead_on(rule, times)`: on the dates a named rule is true
//! for, a `daily_at` schedule fires at other times under its own name, and everything else about
//! it holds on both kinds of day. The test kit, `check`, the simulator and `ChainTest` show it, and
//! `check` refuses each way of writing one that would not do what it says.

use std::panic::{AssertUnwindSafe, catch_unwind};

use downbeat::prelude::*;
use downbeat::testing::{ChainTest, Firing, Schedules, Simulator};

#[task]
async fn archive_quotes(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn clear_quotes(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Two evening sessions in November 2026: a Monday and a Thursday.
fn late_close_days(date: Date) -> bool {
    [downbeat::date!("2026-11-09"), downbeat::date!("2026-11-12")].contains(&date)
}

/// A Sunday session.
fn sunday_sessions(date: Date) -> bool {
    date == downbeat::date!("2026-11-08")
}

fn weekdays(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

fn quotes(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")).instead_on(late_close_days, time!("20:25")).unless_already_done());
    pipeline
        .task(clear_quotes)
        .schedule(daily_at(time!("19:05")).on(weekdays).instead_on(late_close_days, [time!("21:45"), time!("23:00")]))
        .schedule(daily_at(time!("22:00")).label("sunday").on(sunday_sessions));
}

fn definition_of(pipeline: fn(&mut Pipeline)) -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition = definition.pipeline("quotes", pipeline);
    definition
}

/// Each firing of `pipeline` on `date` as `<time> <schedule>: runs for <date>` or `: <reason>`.
fn day_of(pipeline: fn(&mut Pipeline), date: Date) -> Vec<String> {
    let schedules = Schedules::of(definition_of(pipeline)).unwrap();
    let line = |firing: Firing| {
        let what = firing.skipped.unwrap_or_else(|| format!("runs for {}", firing.for_date.unwrap()));
        format!("{} {}: {what}", firing.occurrence.local().strftime("%H:%M"), firing.schedule)
    };
    schedules.day(date).unwrap().into_iter().map(line).collect()
}

fn problems_of(pipeline: fn(&mut Pipeline)) -> Vec<String> {
    let checked = downbeat::testing::check_from(definition_of(pipeline), downbeat::date!("2026-11-01"));
    checked.map_or_else(|problems| problems.lines().to_vec(), |_| Vec::new())
}

fn assert_reported(problems: &[String], expected: &str) {
    assert!(problems.iter().any(|problem| problem.starts_with(expected)), "missing {expected:?} in {problems:#?}");
}

/// Names `clear_quotes` too, so the binary's other task is not reported as named nowhere.
fn and_clear_quotes(pipeline: &mut Pipeline) {
    pipeline.task(clear_quotes).schedule(daily_at(time!("19:05")));
}

#[test]
fn a_special_date_fires_at_its_special_times() {
    assert_eq!(
        day_of(quotes, downbeat::date!("2026-11-09")),
        [
            "20:25 archive_quotes: runs for 2026-11-09",
            "21:45 clear_quotes: runs for 2026-11-09",
            "22:00 clear_quotes_sunday: 2026-11-09 is not one of sunday_sessions",
            "23:00 clear_quotes: runs for 2026-11-09",
        ]
    );
    assert_eq!(
        day_of(quotes, downbeat::date!("2026-11-10")),
        [
            "17:00 archive_quotes: runs for 2026-11-10",
            "19:05 clear_quotes: runs for 2026-11-10",
            "22:00 clear_quotes_sunday: 2026-11-10 is not one of sunday_sessions",
        ]
    );
    let late =
        downbeat::testing::task_on_date(definition_of(quotes), "clear_quotes", downbeat::date!("2026-11-09"), None)
            .unwrap();
    assert!(late.contains("\n    2026-11-09 is one of late_close_days: at 21:45, 23:00 instead of 19:05\n"), "{late}");
    let usual =
        downbeat::testing::task_on_date(definition_of(quotes), "clear_quotes", downbeat::date!("2026-11-10"), None)
            .unwrap();
    assert!(!usual.contains("instead of"), "{usual}");
}

fn saturday_sessions(date: Date) -> bool {
    date == downbeat::date!("2026-11-14")
}

fn weekdays_with_a_saturday_session(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")).on(weekdays).instead_on(saturday_sessions, time!("20:25")));
    and_clear_quotes(pipeline);
}

#[test]
fn on_binds_both_kinds_of_day() {
    let saturday = day_of(weekdays_with_a_saturday_session, downbeat::date!("2026-11-14"));
    assert!(saturday.contains(&"20:25 archive_quotes: 2026-11-14 is not one of weekdays".to_owned()), "{saturday:#?}");
    let schedules = Schedules::of(definition_of(weekdays_with_a_saturday_session)).unwrap();
    assert!(schedules.on("archive_quotes", downbeat::date!("2026-11-14")).unwrap().is_empty());
    // A Sunday session under `.on(weekdays)` is a second schedule with its own `.on`.
    let sunday = day_of(quotes, downbeat::date!("2026-11-08"));
    assert!(sunday.contains(&"19:05 clear_quotes: 2026-11-08 is not one of weekdays".to_owned()), "{sunday:#?}");
    assert!(sunday.contains(&"22:00 clear_quotes_sunday: runs for 2026-11-08".to_owned()), "{sunday:#?}");
}

fn on_sundays(date: Date) -> bool {
    date.weekday() == Weekday::Sunday
}

fn on_weekends(date: Date) -> bool {
    matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

fn two_rules_true_on_sundays(pipeline: &mut Pipeline) {
    pipeline.task(archive_quotes).schedule(
        daily_at(time!("17:00")).instead_on(on_sundays, time!("20:25")).instead_on(on_weekends, time!("21:25")),
    );
    and_clear_quotes(pipeline);
}

#[test]
fn the_first_of_two_rules_wins_and_check_refuses_the_overlap() {
    let times = |date: Date| -> Vec<String> {
        let schedules = Schedules::of(definition_of(two_rules_true_on_sundays)).unwrap();
        let on = schedules.on("archive_quotes", date).unwrap();
        on.iter().map(|occurrence| occurrence.local().strftime("%H:%M").to_string()).collect()
    };
    assert_eq!(times(downbeat::date!("2026-11-06")), ["17:00"], "a Friday");
    assert_eq!(times(downbeat::date!("2026-11-07")), ["21:25"], "a Saturday");
    assert_eq!(times(downbeat::date!("2026-11-08")), ["20:25"], "a Sunday: the first rule written wins");

    assert_eq!(
        problems_of(two_rules_true_on_sundays),
        [
            "archive_quotes: on 2026-11-01, its .instead_on rules on_sundays and on_weekends are both true, so only on_sundays's times apply; make the rules exclusive"
        ]
    );
}

fn on_an_every_schedule(pipeline: &mut Pipeline) {
    pipeline.task(archive_quotes).schedule(every(10.minutes()).instead_on(late_close_days, time!("20:25")));
    and_clear_quotes(pipeline);
}

fn with_no_time(pipeline: &mut Pipeline) {
    pipeline.task(archive_quotes).schedule(daily_at(time!("17:00")).instead_on(late_close_days, Vec::new()));
    and_clear_quotes(pipeline);
}

fn rule_as_a_closure(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")).instead_on(|date: Date| late_close_days(date), time!("20:25")));
    and_clear_quotes(pipeline);
}

#[test]
fn check_refuses_every_no_time_and_a_closure() {
    assert_reported(
        &problems_of(on_an_every_schedule),
        "archive_quotes: instead_on gives a daily_at schedule other times on some dates; an every schedule has none to replace",
    );
    assert_reported(
        &problems_of(with_no_time),
        "archive_quotes: its .instead_on(late_close_days, …) gives no time; for no run on these dates, give the schedule an .on(…) rule that is false on them",
    );
    assert_reported(
        &problems_of(rule_as_a_closure),
        "archive_quotes: its .instead_on rule is a closure; write it as a named function",
    );
    assert!(problems_of(quotes).is_empty(), "{:#?}", problems_of(quotes));

    let checked = downbeat::testing::check(definition_of(quotes)).unwrap();
    for line in [
        "    schedule: Asia/Kolkata daily at 17:00, instead on late_close_days at 20:25, unless already done\n",
        "    schedule: Asia/Kolkata daily at 19:05, instead on late_close_days at 21:45, 23:00, on weekdays\n",
    ] {
        assert!(checked.pipelines.contains(line), "{line:?} in {}", checked.pipelines);
    }
}

#[tokio::test]
async fn catching_up_across_a_special_day_runs_the_special_time() {
    let saturday_evening = downbeat::date!("2026-11-07").to_datetime(time!("18:00"));
    let schedules = Schedules::of(definition_of(quotes)).unwrap();
    let after = downbeat::time::at(downbeat::date!("2026-11-08"), time!("18:00"), "Asia/Kolkata");
    let special = downbeat::time::at(downbeat::date!("2026-11-09"), time!("20:25"), "Asia/Kolkata");
    assert_eq!(
        schedules.next_after("archive_quotes", after).unwrap(),
        Some(special),
        "the next time is the special one"
    );

    // Down across Sunday's 17:00 and Monday's special 20:25: only the newest missed time runs.
    let mut sim = Simulator::stubbed(definition_of(quotes), saturday_evening).unwrap();
    sim.outage_until(downbeat::date!("2026-11-09").to_datetime(time!("21:00"))).await;
    let runs: Vec<(Option<String>, Timestamp)> =
        sim.runs_of(archive_quotes).into_iter().map(|run| (run.schedule, run.due_at)).collect();
    assert_eq!(runs, [(Some("archive_quotes".to_owned()), special)]);
}

fn panics_on_purpose(_date: Date) -> bool {
    panic!("the special rule panics on purpose")
}

fn a_panicking_special_rule(pipeline: &mut Pipeline) {
    pipeline.task(archive_quotes).schedule(daily_at(time!("17:00")).instead_on(panics_on_purpose, time!("20:25")));
    and_clear_quotes(pipeline);
}

#[test]
fn a_special_rule_that_panics_names_itself() {
    let what = "the .instead_on rule panics_on_purpose of schedule archive_quotes panicked: the special rule panics on purpose";
    let schedules = Schedules::of(definition_of(a_panicking_special_rule)).unwrap();
    let failed = schedules.on("archive_quotes", downbeat::date!("2026-11-09")).unwrap_err();
    assert_eq!(failed.to_string(), what);
    assert_eq!(problems_of(a_panicking_special_rule), [format!("archive_quotes: on 2026-11-01, {what}")]);
}

#[test]
fn chain_test_fires_at_a_special_time_only_on_its_day() {
    let test = ChainTest::of(definition_of(quotes)).unwrap();
    let late_close = downbeat::date!("2026-11-09");
    assert_eq!(test.fire("archive_quotes", late_close.to_datetime(time!("20:25"))).ready(), ["archive_quotes"]);
    let usual = downbeat::date!("2026-11-10");
    assert_eq!(test.fire("archive_quotes", usual.to_datetime(time!("17:00"))).ready(), ["archive_quotes"]);

    for (date, at) in [(late_close, time!("17:00")), (usual, time!("20:25"))] {
        let fired = catch_unwind(AssertUnwindSafe(|| test.fire("archive_quotes", date.to_datetime(at))));
        let panic = fired.expect_err("no occurrence then");
        let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(message.contains("archive_quotes has no occurrence at"), "{message}");
    }
}

fn seven_pm(date: Date) -> civil::DateTime {
    date.to_datetime(time!("19:00"))
}

fn fridays(date: Date) -> bool {
    date.weekday() == Weekday::Friday
}

fn a_late_special_time(pipeline: &mut Pipeline) {
    pipeline
        .task(archive_quotes)
        .schedule(daily_at(time!("17:00")).instead_on(fridays, time!("20:25")).start_by(seven_pm));
    and_clear_quotes(pipeline);
}

#[test]
fn a_special_time_always_after_the_latest_start_is_reported() {
    assert_eq!(
        problems_of(a_late_special_time),
        [
            "archive_quotes: its time 20:25 is after the latest start, set by start_by seven_pm, on every date it fires from 2026-11-01 to 2027-11-01, so it can never start a run; move it earlier or remove it"
        ]
    );
}
