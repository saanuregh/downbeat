//! Schedules across clock changes, asked through the test kit, which uses the functions a scheduler
//! fires with: what a scheduler finds missed over a change, and its next time after one. Clocks in
//! New York moved from 02:00 EST to 03:00 EDT on 2026-03-08 and from 02:00 EDT back to 01:00 EST on
//! 2026-11-01.

use chrono::{DateTime, TimeZone, Utc};
use downbeat::prelude::*;
use downbeat::testing::Schedules;

#[job]
async fn tick(_run: Run) -> JobResult<()> {
    Ok(())
}

fn clock(pipeline: &mut Pipeline) {
    pipeline
        .job(tick)
        .schedule(every(1.hours()).named("hourly"))
        .schedule(every(90.minutes()).named("every_ninety_minutes"))
        .schedule(daily_at(["01:30"]).named("half_past_one"))
        .schedule(daily_at(["02:30"]).named("half_past_two"));
}

fn schedules() -> Schedules {
    let mut definition = Definition::new();
    definition.zone("America/New_York");
    definition.pipeline("clock", clock);
    Schedules::of(definition, None).unwrap()
}

fn utc(month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, month, day, hour, minute, 0).unwrap()
}

#[tokio::test]
async fn a_scheduler_down_over_the_autumn_change_finds_the_repeated_hour_too() {
    let missed = schedules().between("hourly", utc(11, 1, 3, 0), utc(11, 1, 9, 0)).await.unwrap();
    let at: Vec<_> = missed.iter().map(Occurrence::at).collect();
    // Local 00:00 EDT, 01:00 EDT, 01:00 EST, 02:00, 03:00 and 04:00 EST.
    assert_eq!(at, [4, 5, 6, 7, 8, 9].map(|hour| utc(11, 1, hour, 0)));
}

#[tokio::test]
async fn a_time_that_happens_twice_fires_once_on_the_autumn_day() {
    let day = schedules().between("half_past_one", utc(11, 1, 4, 0), utc(11, 2, 5, 0)).await.unwrap();
    let at: Vec<_> = day.iter().map(Occurrence::at).collect();
    assert_eq!(at, [utc(11, 1, 5, 30)], "01:30 EDT, the earlier of the two");
}

#[tokio::test]
async fn a_time_that_does_not_exist_is_next_at_the_first_valid_minute() {
    // 23:00 EST on the evening before the change.
    let next = schedules().next_after("half_past_two", utc(3, 8, 4, 0)).await.unwrap();
    assert_eq!(next, Some(utc(3, 8, 7, 0)), "03:00 EDT");
}

#[tokio::test]
async fn every_counts_elapsed_time_over_the_spring_change() {
    // From local midnight, 05:00 UTC: 00:00 and 01:30 EST, then ninety minutes later 04:00 EDT.
    // Counting the wall clock instead would give 03:00 EDT, 07:00 UTC.
    let next = schedules().next_after("every_ninety_minutes", utc(3, 8, 6, 30)).await.unwrap();
    assert_eq!(next, Some(utc(3, 8, 8, 0)));
}
