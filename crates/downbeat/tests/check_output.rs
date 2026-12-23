//! `check`'s output: a definition with no schedule rules prints what it printed before the
//! year-ahead pass existed, and a schedule whose task's dates rule turns off every date of the year
//! ahead is a warning, not a problem; pipelines and tasks print in the
//! order they are written.

use downbeat::prelude::*;

fn weekdays_only(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

#[task]
async fn on_weekdays(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

#[task]
async fn after_weekdays(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// A market that has not opened yet: none of its dates is in the year ahead.
fn not_open_yet(_date: Date) -> bool {
    false
}

fn definition(with_rule: bool) -> Definition {
    let mut definition = Definition::new("Europe/London");
    definition = definition.pipeline("weekdays", move |pipeline: &mut Pipeline| {
        let task = pipeline.task(on_weekdays);
        let mut task = if with_rule { task.dates(not_open_yet) } else { task.dates(weekdays_only) }
            .schedule(daily_at([time!("09:00"), time!("17:30")]).label("weekday_mornings"))
            .schedule(every(15.minutes()).label("quarter_hours"));
        if with_rule {
            task = task.schedule(daily_at(time!("09:00")).label("for_the_day_before").for_previous_date());
        }
        let _ = task;
        pipeline.task(after_weekdays).after(on_weekdays);
    });
    definition = definition.pipeline("after_hours", |pipeline: &mut Pipeline| {
        pipeline.task(late);
        pipeline.task(early);
    });
    definition
}

#[test]
fn a_definition_without_rules_checks_as_before() {
    let checked = downbeat::testing::check(definition(false)).unwrap();
    assert_eq!(checked.pipelines, PINNED, "{}", checked.pipelines);
    assert!(checked.warnings.is_empty(), "{:#?}", checked.warnings);
}

#[test]
fn a_task_with_no_date_in_the_year_ahead_is_a_warning_for_each_schedule_not_a_problem() {
    let checked = downbeat::testing::check(definition(true)).unwrap();
    let subjects: Vec<&str> = checked.warnings.iter().filter_map(|warning| warning.split(':').next()).collect();
    let schedules = ["on_weekdays_for_the_day_before", "on_weekdays_quarter_hours", "on_weekdays_weekday_mornings"];
    assert_eq!(subjects, schedules, "{:#?}", checked.warnings);
    assert!(checked.warnings.iter().all(|warning| warning.contains("not_open_yet")), "{:#?}", checked.warnings);
}

#[test]
fn a_setting_other_than_its_default_is_printed() {
    let mut stopped = definition(false);
    stopped = stopped.settings(Settings { ok_after_stop: OkAfterStop::Stopped, ..Settings::DEFAULT });
    let checked = downbeat::testing::check(stopped).unwrap();
    assert_eq!(checked.pipelines, format!("{PINNED}an Ok after a shutdown's stop request ends as stopped\n"));
}

#[test]
fn pipelines_and_their_tasks_print_in_the_order_they_are_written() {
    let checked = downbeat::testing::check(definition(false)).unwrap();
    let names: Vec<&str> = checked.pipelines.lines().filter(|line| !line.starts_with("    ")).map(str::trim).collect();
    assert_eq!(
        names,
        ["weekdays", "on_weekdays", "after_weekdays", "after_hours", "late", "early"],
        "{}",
        checked.pipelines
    );
}

#[test]
fn checked_tasks_are_in_the_order_check_prints() {
    let checked = downbeat::testing::check(definition(true)).unwrap();
    let names: Vec<&str> = checked.tasks.iter().map(|task| task.name).collect();
    assert_eq!(names, ["on_weekdays", "after_weekdays", "late", "early"]);
    let task = checked.task(on_weekdays);
    assert_eq!(task.pipeline, "weekdays");
    assert_eq!(
        task.schedules,
        ["on_weekdays_weekday_mornings", "on_weekdays_quarter_hours", "on_weekdays_for_the_day_before"]
    );
    assert_eq!(checked.task("late").pipeline, "after_hours");
}

#[test]
fn a_flagged_entry_prints_both_waits() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("p", |pipeline: &mut Pipeline| {
        pipeline.task(late).if_not_ready_wait_for_next_scheduled_time().schedule(daily_at(time!("18:00")));
    });
    let checked = downbeat::testing::check(definition).unwrap();
    let line = "    if not ready wait for the next scheduled time, otherwise 1m\n";
    assert!(checked.pipelines.contains(line), "missing {line:?} in\n{}", checked.pipelines);
}

fn waits_for_early() -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("p", |pipeline: &mut Pipeline| {
        pipeline.task(on_weekdays).dates(weekdays_only);
        pipeline.task(late).waits_for(on_weekdays.done_on_same_date());
    });
    definition
}

#[test]
fn check_prints_a_wait() {
    let checked = downbeat::testing::check(waits_for_early()).unwrap();
    let line = "  late\n    waits for on_weekdays for the same date\n";
    assert!(checked.pipelines.contains(line), "missing {line:?} in\n{}", checked.pipelines);

    let on = |date| downbeat::testing::task_on_date(waits_for_early(), late, date, None).unwrap();
    let thursday = on(date!("2026-12-17"));
    assert!(thursday.contains("\nWaits for:\n  on_weekdays to succeed for 2026-12-17\n"), "{thursday}");
    let saturday = on(date!("2026-12-19"));
    let holds = "\nWaits for:\n  on_weekdays: holds, 2026-12-19 is not one of weekdays_only\n";
    assert!(saturday.contains(holds), "{saturday}");
}

#[task]
async fn fetch(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn build(_run: Run, _fetched: u32) -> TaskResult<u32> {
    Ok(2)
}

#[task]
async fn report(_run: Run, _both: (u32, u32)) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn digest(_run: Run, _both: (u32, u32)) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn archive(_run: Run, _fetched: u32) -> TaskResult<()> {
    Ok(())
}

#[test]
fn check_shows_what_follows_a_task() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("prices", |pipeline: &mut Pipeline| {
        pipeline.task(fetch).schedule(daily_at(time!("09:00")));
        pipeline.task(build).after(fetch.when_changed());
    });
    definition = definition.pipeline("reports", |pipeline: &mut Pipeline| {
        pipeline.task(report).after((fetch, build));
        pipeline.task(digest).after((fetch, build));
        pipeline.task(archive).after(fetch);
    });
    let checked = downbeat::testing::check(definition).unwrap();
    let fetch_lines = "    then: build (when changed)\n    then, in reports: report and digest (with build); archive\n";
    assert!(checked.pipelines.contains(fetch_lines), "missing {fetch_lines:?} in\n{}", checked.pipelines);
    let build_lines = "    then, in reports: report and digest (with fetch)\n";
    assert!(checked.pipelines.contains(build_lines), "missing {build_lines:?} in\n{}", checked.pipelines);
    let then_lines = checked.pipelines.lines().filter(|line| line.trim_start().starts_with("then")).count();
    assert_eq!(then_lines, 3, "{}", checked.pipelines);
}

#[task]
async fn late(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn early(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Recorded from `check` before the year-ahead pass existed, with each task's longest run, which
/// `check` prints since, with an `every` schedule's default window, and in the order written.
const PINNED: &str = "weekdays\n  on_weekdays\n    schedule (on_weekdays_weekday_mornings): Europe/London daily at 09:00, 17:30\n    schedule (on_weekdays_quarter_hours): Europe/London every 15m, start within 15m, expires quietly\n    for dates by weekdays_only\n    each try up to 5m; no retry; at most 5m of work\n    then: after_weekdays\n  after_weekdays\n    after on_weekdays\n    each try up to 5m; no retry; at most 5m of work\nafter_hours\n  late\n    started only by people and programs\n    each try up to 5m; no retry; at most 5m of work\n  early\n    started only by people and programs\n    each try up to 5m; no retry; at most 5m of work\n";
