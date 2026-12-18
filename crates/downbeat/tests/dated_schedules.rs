//! A task's schedules fire only on the task's own dates; a schedule may pick the date before, and
//! with an `.on` rule may run only on the day after one of the task's dates or only on its rule's
//! dates; a dates rule that takes the input is asked with the input each schedule gives. A
//! schedule's own window sets by when each run it makes may start; the task's `not_before` holds a
//! run that fires too early.

use downbeat::jiff::SignedDuration;
use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// Monday to Friday are a session's dates; the weekend is not.
fn weekdays_only(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

#[task]
async fn session_summary(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// The day before was a session, so each session runs once, the morning after.
fn after_a_session(date: Date) -> bool {
    weekdays_only(date.yesterday().unwrap())
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline
        .task(session_summary)
        .dates(weekdays_only)
        .schedule(daily_at(time!("18:00")).label("summary_evening"))
        .schedule(daily_at(time!("07:30")).label("summary_next_morning").for_previous_date())
        .schedule(daily_at(time!("06:00")).label("summary_after_a_session").on(after_a_session).for_previous_date());
}

/// Every task in this test binary must be in the definition, so both tests share one.
fn definition() -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition = definition.pipeline("sessions", sessions);
    definition = definition.pipeline("markets", markets);
    definition = definition.pipeline("backups", backups);
    definition = definition.pipeline("polling", polling);
    definition = definition.pipeline("windows", windows);
    definition
}

#[test]
fn a_dated_task_s_schedule_skips_dates_the_task_does_not_have() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let saturday = friday.tomorrow().unwrap();

    assert_eq!(schedules.on("session_summary_summary_evening", friday).unwrap().len(), 1);
    assert!(
        schedules.on("session_summary_summary_evening", saturday).unwrap().is_empty(),
        "Saturday is not a date of the task"
    );
    // A schedule for the date before still fires on a day the task does not have.
    let firings = schedules.day(saturday).unwrap();
    let morning: Vec<_> = firings
        .iter()
        .filter(|firing| firing.task == "session_summary")
        .map(|firing| (firing.schedule.as_str(), firing.for_date))
        .collect();
    assert_eq!(
        morning,
        [
            ("session_summary_summary_after_a_session", Some(friday)),
            ("session_summary_summary_next_morning", Some(friday))
        ]
    );
}

#[test]
fn a_rule_can_run_only_the_morning_after_each_session() {
    use Weekday::{Friday, Monday, Saturday, Thursday, Tuesday, Wednesday};
    let schedules = Schedules::of(definition()).unwrap();
    let monday = downbeat::date!("2026-11-23");
    let mut fired = Vec::new();
    for day in std::iter::successors(Some(monday), |d| d.tomorrow().ok()).take(8) {
        for occurrence in schedules.on("session_summary_summary_after_a_session", day).unwrap() {
            let for_date = schedules.date_for("session_summary_summary_after_a_session", &occurrence).unwrap();
            fired.push((day.weekday(), for_date.map(Date::weekday)));
        }
    }
    // Not Monday (after Sunday) nor Sunday (after Saturday): Friday's session is processed once.
    assert_eq!(
        fired,
        [
            (Tuesday, Some(Monday)),
            (Wednesday, Some(Tuesday)),
            (Thursday, Some(Wednesday)),
            (Friday, Some(Thursday)),
            (Saturday, Some(Friday))
        ]
    );
    // For the session before, without asking about the day before, Friday repeats on Sunday and
    // Monday.
    let sunday = downbeat::date!("2026-11-29");
    assert_eq!(schedules.on("session_summary_summary_next_morning", sunday).unwrap().len(), 1);
}

/// Takes no date: it acts on "today", but only on a session's dates.
#[task]
async fn session_clear(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// A market's sessions: the closed market has none, any other the weekdays.
fn market_days(date: Date, market: &String) -> bool {
    market != "closed" && weekdays_only(date)
}

/// Dated, for one market's session, by the market's own dates.
#[task]
async fn market_summary(_run: Run, date: ForDate, market: String) -> TaskResult<()> {
    let _ = (date, market);
    Ok(())
}

fn markets(pipeline: &mut Pipeline) {
    pipeline.task(session_clear).dates(weekdays_only).schedule(daily_at(time!("08:00")));
    let mut summary = pipeline.task(market_summary).dates(market_days);
    for market in ["open", "closed"] {
        let input = market.to_owned();
        summary = summary.schedule(daily_at(time!("18:00")).with_input(input.clone()).label(market)).schedule(
            daily_at(time!("06:00"))
                .with_input(input.clone())
                .label(format!("market_morning_{market}"))
                .on(after_a_session)
                .for_previous_date(),
        );
    }
}

#[test]
fn a_task_s_dates_and_an_input_aware_rule_leave_out_dates_from_its_schedules() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let saturday = friday.tomorrow().unwrap();

    assert_eq!(schedules.on("session_clear", friday).unwrap().len(), 1);
    assert!(
        schedules.on("session_clear", saturday).unwrap().is_empty(),
        "the dates of a task that does not read its date hold too"
    );

    assert_eq!(schedules.on("market_summary_open", friday).unwrap().len(), 1);
    assert!(schedules.on("market_summary_open", saturday).unwrap().is_empty());
    assert!(
        schedules.on("market_summary_closed", friday).unwrap().is_empty(),
        "the rule reads the input the schedule gives"
    );
    // The day before is asked with the input each schedule gives too.
    assert_eq!(schedules.on("market_summary_market_morning_open", saturday).unwrap().len(), 1);
    assert!(schedules.on("market_summary_market_morning_closed", saturday).unwrap().is_empty());
}

#[task]
async fn weekly_backup(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn saturdays(date: Date) -> bool {
    date.weekday() == Weekday::Saturday
}

fn backups(pipeline: &mut Pipeline) {
    pipeline.task(weekly_backup).schedule(daily_at(time!("03:00")).on(saturdays));
}

#[test]
fn a_schedule_on_a_rule_fires_only_on_the_rule_s_dates_and_names_it_when_it_skips() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");

    let fired: Vec<Date> = std::iter::successors(Some(friday), |d| d.tomorrow().ok())
        .take(9)
        .filter(|day| !schedules.on("weekly_backup", *day).unwrap().is_empty())
        .collect();

    assert_eq!(fired, [downbeat::date!("2026-11-28"), downbeat::date!("2026-12-05")]);
    let firing = schedules.day(friday).unwrap().into_iter().find(|firing| firing.schedule == "weekly_backup").unwrap();
    assert_eq!(firing.skipped.as_deref(), Some("2026-11-27 is not one of saturdays"));
}

/// Its function takes no date; its runs still each have one.
#[task]
async fn polls(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn polling(pipeline: &mut Pipeline) {
    pipeline.task(polls).schedule(every(30.minutes()));
}

#[test]
fn an_every_task_s_runs_on_each_side_of_local_midnight_are_for_different_dates() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let saturday = friday.tomorrow().unwrap();
    let polls_on = |date| schedules.on("polls", date).unwrap();

    let (before, after) = (polls_on(friday).pop().unwrap(), polls_on(saturday).remove(0));
    assert_eq!((before.local().time(), after.local().time()), (time!("23:30"), time!("00:00")));
    let dates = [&before, &after].map(|occurrence| schedules.date_for("polls", occurrence).unwrap());
    assert_eq!(dates, [Some(friday), Some(saturday)], "each run is for its occurrence's local date");
}

#[task]
async fn confirm_archive(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn load_prices(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn sync_quotes(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// 19:00 on the date, a local time.
fn archive_deadline(date: Date) -> civil::DateTime {
    date.to_datetime(time!("19:00"))
}

/// 07:00 on the date, a local time.
fn prices_published(date: Date) -> civil::DateTime {
    date.to_datetime(time!("07:00"))
}

/// 09:00 on the date, a local time.
fn prices_stale(date: Date) -> civil::DateTime {
    date.to_datetime(time!("09:00"))
}

#[task]
async fn close_books(_run: Run, market: String) -> TaskResult<()> {
    let _ = market;
    Ok(())
}

/// The closed market has no deadline; any other closes its books by 21:00.
fn books_deadline(date: Date, market: &String) -> Option<civil::DateTime> {
    (market != "closed").then(|| date.to_datetime(time!("21:00")))
}

fn windows(pipeline: &mut Pipeline) {
    pipeline.task(close_books).schedule(
        ["open", "closed"].map(|market| {
            daily_at(time!("20:00")).with_input(market.to_owned()).label(market).start_by(books_deadline)
        }),
    );
    pipeline.task(confirm_archive).schedule(
        daily_at([time!("17:05"), time!("18:05")])
            .label("confirm_from_the_bucket")
            .start_by(archive_deadline)
            .expire_quietly(),
    );
    pipeline
        .task(load_prices)
        .not_before(prices_published)
        .schedule(daily_at(time!("06:00")).label("load_early").start_by(prices_stale))
        .schedule(daily_at(time!("08:00")).label("load_late"));
    pipeline
        .task(sync_quotes)
        .schedule(every(30.minutes()).label("sync_often"))
        .schedule(every(1.hours()).label("sync_hourly").start_within(3.hours()));
}

fn kolkata(date: Date, time: Time) -> Timestamp {
    downbeat::time::at(date, time, "Asia/Kolkata")
}

#[test]
fn a_schedule_s_start_by_is_the_expiry_of_each_run_it_makes() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let firings: Vec<_> = schedules
        .day(friday)
        .unwrap()
        .into_iter()
        .filter(|firing| firing.schedule == "confirm_archive_confirm_from_the_bucket")
        .map(|firing| (firing.occurrence.local().time(), firing.waits_for, firing.expires_at, firing.expires_quietly))
        .collect();
    let deadline = Some(kolkata(friday, time!("19:00")));
    assert_eq!(firings, [(time!("17:05"), None, deadline, true), (time!("18:05"), None, deadline, true)]);
}

#[test]
fn a_run_before_its_task_s_not_before_waits_for_it_within_both_windows() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let day = schedules.of_task(load_prices).day(friday).unwrap();
    let starts: Vec<_> = day
        .iter()
        .map(|firing| {
            (firing.schedule.as_str(), firing.earliest_start, firing.latest_start, firing.waits_for.as_deref())
        })
        .collect();
    let saturday = friday.tomorrow().unwrap();
    assert_eq!(
        starts,
        [
            (
                "load_prices_load_early",
                Some(kolkata(friday, time!("07:00"))),
                Some(kolkata(friday, time!("09:00"))),
                Some("prices_published")
            ),
            (
                "load_prices_load_late",
                Some(kolkata(friday, time!("08:00"))),
                Some(kolkata(saturday, time!("08:00"))),
                None
            ),
        ],
        "the earlier run waits for the task's not_before and must start by its schedule's start_by; the later one \
         starts when it fires and has the task's start_within"
    );
    assert!(!day[1].expires_quietly && day[1].expires_at.is_none(), "{day:#?}");

    let printed = downbeat::testing::day(definition(), friday).unwrap();
    assert!(
        printed.contains(
            "\n06:00  load_prices_load_early: load_prices for 2026-11-27, may start 07:00 until 09:00, waits 1h for prices_published\n"
        ),
        "{printed}"
    );
    assert!(
        printed.contains(
            "\n08:00  load_prices_load_late: load_prices for 2026-11-27, may start 08:00 until 2026-11-28 08:00\n"
        ),
        "{printed}"
    );
}

#[test]
fn an_every_schedule_s_runs_expire_quietly_one_interval_after_they_are_due_unless_it_says_otherwise() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let day = schedules.of_task(sync_quotes).day(friday).unwrap();
    let often = day.iter().find(|firing| firing.schedule == "sync_quotes_sync_often").unwrap();
    assert_eq!(often.expires_at, Some(often.occurrence.at() + SignedDuration::from_mins(30)));
    assert!(often.expires_quietly && often.waits_for.is_none(), "{often:?}");
    assert_eq!(often.latest_start, often.expires_at, "its start_within is shorter than the task's");
    let hourly = day.iter().find(|firing| firing.schedule == "sync_quotes_sync_hourly").unwrap();
    assert_eq!(hourly.expires_at, Some(hourly.occurrence.at() + SignedDuration::from_hours(3)), "its start_within");
    assert!(hourly.expires_quietly, "an every schedule's runs always expire quietly");
}

#[test]
fn a_schedule_s_time_function_may_read_the_schedule_s_input() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let day = schedules.of_task(close_books).day(friday).unwrap();
    let expiries: Vec<_> = day.iter().map(|firing| (firing.schedule.as_str(), firing.expires_at)).collect();
    assert_eq!(
        expiries,
        [("close_books_closed", None), ("close_books_open", Some(kolkata(friday, time!("21:00"))))],
        "None sets no bound"
    );
}
