//! A dated job linked with `.after` and no `dates` rule has its dated parent's dates, through a
//! chain of such followers; its own `dates` rule wins.

use chrono::Datelike;
use downbeat::prelude::*;
use downbeat::testing::Schedules;

struct Calendar;

/// Monday to Friday are a session's dates; the weekend is not.
fn weekdays_only(date: NaiveDate, _: &Calendar) -> DateIs {
    if date.weekday().number_from_monday() > 5 { DateIs::Off("the weekend".into()) } else { DateIs::Open }
}

/// Every date is one.
fn every_day(_date: NaiveDate, _: &Calendar) -> DateIs {
    DateIs::Open
}

#[job(dates = weekdays_only)]
async fn session_close(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `session_close` with no `dates` rule: it has the session's dates.
#[job]
async fn close_publish(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `close_publish`, which has no `dates` rule of its own either.
#[job]
async fn close_archive(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `session_close` but names its own dates, which win.
#[job(dates = every_day)]
async fn close_note(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn closes(pipeline: &mut Pipeline) {
    pipeline.job(session_close);
    pipeline.job(close_publish).after(session_close).schedule(daily_at(["19:00"]).named("publish_evening"));
    pipeline
        .job(close_archive)
        .after(close_publish)
        .schedule(daily_at(["07:30"]).named("archive_next_morning").for_previous_date());
    pipeline.job(close_note).after(session_close).schedule(daily_at(["20:00"]).named("note_evening"));
}

#[tokio::test]
async fn a_follower_without_dates_has_its_dated_parent_s_dates() {
    let mut definition = Definition::new("Asia/Kolkata");
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Calendar) });
    definition.pipeline("closes", closes);
    let schedules = Schedules::of(definition, None).unwrap();
    let friday = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
    let saturday = friday.succ_opt().unwrap();
    let monday = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();

    assert_eq!(schedules.on("publish_evening", friday).await.unwrap().len(), 1);
    assert!(
        schedules.on("publish_evening", saturday).await.unwrap().is_empty(),
        "the parent's rule turns Saturday off"
    );
    let morning = schedules.on("archive_next_morning", monday).await.unwrap();
    assert_eq!(
        schedules.date_for("archive_next_morning", &morning[0]).await.unwrap(),
        Some(friday),
        "a follower of a follower has the first one's dates too"
    );
    assert_eq!(schedules.on("note_evening", saturday).await.unwrap().len(), 1, "an own .dates wins");
}
