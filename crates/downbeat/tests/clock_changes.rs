//! Schedules across clock changes, asked through the test kit, which uses the functions a server
//! fires with: what a server finds missed over a change, and its next time after one. Clocks in
//! New York moved from 02:00 EST to 03:00 EDT on 2026-03-08 and from 02:00 EDT back to 01:00 EST on
//! 2026-11-01.

use downbeat::jiff::tz::Offset;
use downbeat::prelude::*;
use downbeat::testing::{Occurrence, Schedules};

#[task]
async fn tick(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn clock(pipeline: &mut Pipeline) {
    pipeline
        .task(tick)
        .schedule(every(1.hours()).label("hourly"))
        .schedule(every(90.minutes()).label("every_ninety_minutes"));
}

fn schedules() -> Schedules {
    let mut definition = Definition::new("America/New_York");
    definition = definition.pipeline("clock", clock);
    Schedules::of(definition).unwrap()
}

fn utc(month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
    Offset::UTC.to_timestamp(Date::new(2026, month, day).unwrap().at(hour, minute, 0, 0)).unwrap()
}

#[test]
fn a_server_down_over_the_autumn_change_finds_the_repeated_hour_too() {
    let missed = schedules().between("tick_hourly", utc(11, 1, 3, 0), utc(11, 1, 9, 0)).unwrap();
    let at: Vec<_> = missed.iter().map(Occurrence::at).collect();
    // Local 00:00 EDT, 01:00 EDT, 01:00 EST, 02:00, 03:00 and 04:00 EST.
    assert_eq!(at, [4, 5, 6, 7, 8, 9].map(|hour| utc(11, 1, hour, 0)));
}

#[test]
fn every_counts_elapsed_time_over_the_spring_change() {
    // From local midnight, 05:00 UTC: 00:00 and 01:30 EST, then ninety minutes later 04:00 EDT.
    // Counting the wall clock instead would give 03:00 EDT, 07:00 UTC.
    let next = schedules().next_after("tick_every_ninety_minutes", utc(3, 8, 6, 30)).unwrap();
    assert_eq!(next, Some(utc(3, 8, 8, 0)));
}
