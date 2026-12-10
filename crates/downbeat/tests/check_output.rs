//! `check`'s output: a definition with no schedule rules prints what it printed before the
//! year-ahead pass existed, and a schedule whose picked date its task's dates rule turns off on
//! every occurrence of the year ahead is a warning, not a problem; pipelines and tasks print in the
//! order they are written.

use chrono::Datelike as _;
use downbeat::prelude::*;

fn weekdays_only(date: NaiveDate) -> bool {
    !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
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
fn not_open_yet(_date: NaiveDate) -> bool {
    false
}

fn definition(with_rule: bool) -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Europe::London);
    definition.pipeline("weekdays", move |pipeline: &mut Pipeline| {
        let task = pipeline.task(on_weekdays);
        let mut task = if with_rule { task.dates(not_open_yet) } else { task.dates(weekdays_only) }
            .schedule(daily_at([time!("09:00"), time!("17:30")]).named("weekday_mornings"))
            .schedule(every(15.minutes()).named("quarter_hours"));
        if with_rule {
            task = task.schedule(daily_at(time!("09:00")).named("for_the_day_before").for_previous_date());
        }
        let _ = task;
        pipeline.task(after_weekdays).after(on_weekdays);
    });
    definition.pipeline("after_hours", |pipeline: &mut Pipeline| {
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
fn a_picked_date_the_task_never_has_is_a_warning_not_a_problem() {
    let checked = downbeat::testing::check(definition(true)).unwrap();
    let warning = checked.warnings.iter().find(|warning| warning.starts_with("for_the_day_before: ")).unwrap();
    assert!(warning.contains("not_open_yet"), "{warning}");
    assert_eq!(checked.warnings.len(), 1, "{:#?}", checked.warnings);
}

#[test]
fn a_setting_other_than_its_default_is_printed() {
    let mut stopped = definition(false);
    stopped.settings(Settings { ok_after_stop: OkAfterStop::Stopped, ..Settings::DEFAULT });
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
const PINNED: &str = "weekdays\n  on_weekdays\n    schedule (weekday_mornings): Europe/London daily at 09:00, 17:30\n    schedule (quarter_hours): Europe/London every 15m, start within 15m, expires quietly\n    for dates by weekdays_only\n    each try up to 5m; no retry; at most 5m of work\n  after_weekdays\n    after on_weekdays\n    each try up to 5m; no retry; at most 5m of work\nafter_hours\n  late\n    started only by people and programs\n    each try up to 5m; no retry; at most 5m of work\n  early\n    started only by people and programs\n    each try up to 5m; no retry; at most 5m of work\n";
