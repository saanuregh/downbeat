//! A dated task linked with `.after` has only its own `dates` rule: without one it has every date,
//! whatever its parent's rule says, and with one it follows that rule.

use chrono::Datelike;
use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// Monday to Friday are a session's dates; the weekend is not.
fn weekdays_only(date: NaiveDate) -> DateIs {
    if date.weekday().number_from_monday() > 5 { DateIs::off("the weekend") } else { DateIs::open() }
}

#[task]
async fn session_close(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `session_close` with no `dates` rule: it has every date.
#[task]
async fn close_publish(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `close_publish`, which has no `dates` rule either.
#[task]
async fn close_archive(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `session_close` and names the same rule itself.
#[task]
async fn close_note(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn closes(pipeline: &mut Pipeline) {
    pipeline.task(session_close).dates(weekdays_only);
    pipeline.task(close_publish).after(session_close).schedule(daily_at([time!("19:00")]).named("publish_evening"));
    pipeline.task(close_archive).after(close_publish).schedule(
        daily_at([time!("07:30")])
            .named("archive_next_morning")
            .decide(|o| Fire::run().for_date(o.date().pred_opt().unwrap())),
    );
    pipeline
        .task(close_note)
        .dates(weekdays_only)
        .after(session_close)
        .schedule(daily_at([time!("20:00")]).named("note_evening"));
}

#[test]
fn a_follower_without_dates_runs_on_a_date_its_parent_s_rule_turns_off() {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
    definition.pipeline("closes", closes);
    let schedules = Schedules::of(definition).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let saturday = friday.succ_opt().unwrap();
    let sunday = saturday.succ_opt().unwrap();
    let monday = sunday.succ_opt().unwrap();

    assert_eq!(
        schedules.on("publish_evening", saturday).unwrap().len(),
        1,
        "the parent's rule turns Saturday off, but the follower has every date"
    );
    let morning = schedules.on("archive_next_morning", monday).unwrap();
    assert_eq!(
        schedules.date_for("archive_next_morning", &morning[0]).unwrap(),
        Some(sunday),
        "a follower of a follower has every date too"
    );
    assert!(schedules.on("note_evening", saturday).unwrap().is_empty(), "its own rule turns Saturday off");
    assert_eq!(schedules.on("note_evening", friday).unwrap().len(), 1);
}
