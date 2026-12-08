//! `check`'s output: a definition with no schedule rules prints what it printed before the
//! year-ahead pass existed, and a schedule whose `.for_date` its task's dates rule turns off on
//! every occurrence of the year ahead is a warning, not a problem.

use chrono::Datelike as _;
use downbeat::prelude::*;

fn weekdays_only(date: NaiveDate) -> DateIs {
    DateIs::open_if(!matches!(date.weekday(), Weekday::Sat | Weekday::Sun), "the weekend")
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

/// The Sunday on or before an occurrence's date.
fn sunday_before(o: &Occurrence) -> NaiveDate {
    o.date() - chrono::Days::new(u64::from(o.weekday().num_days_from_sunday()))
}

fn definition(with_rule: bool) -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Europe::London);
    definition.pipeline("weekdays", move |pipeline: &mut Pipeline| {
        let mut task = pipeline
            .task(on_weekdays)
            .dates(weekdays_only)
            .schedule(daily_at([time!("09:00"), time!("17:30")]).named("weekday_mornings"))
            .schedule(every(15.minutes()).named("quarter_hours"));
        if with_rule {
            task = task.schedule(
                daily_at([time!("09:00")]).named("for_a_sunday").decide(|o| Fire::run().for_date(sunday_before(o))),
            );
        }
        let _ = task;
        pipeline.task(after_weekdays).after(on_weekdays);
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
fn a_for_date_the_task_never_has_is_a_warning_not_a_problem() {
    let checked = downbeat::testing::check(definition(true)).unwrap();
    let warning = checked.warnings.iter().find(|warning| warning.starts_with("for_a_sunday: ")).unwrap();
    assert!(warning.contains("weekdays_only"), "{warning}");
    assert_eq!(checked.warnings.len(), 1, "{:#?}", checked.warnings);
}

/// Recorded from `check` before the year-ahead pass existed, with each task's longest run, which
/// `check` prints since.
const PINNED: &str = "weekdays\n  after_weekdays\n    after on_weekdays\n    each try up to 5m; no retry; at most 5m of work\n  on_weekdays\n    schedule (weekday_mornings): Europe/London daily at 09:00, 17:30\n    schedule (quarter_hours): Europe/London every 15m\n    for dates by weekdays_only\n    each try up to 5m; no retry; at most 5m of work\n";
