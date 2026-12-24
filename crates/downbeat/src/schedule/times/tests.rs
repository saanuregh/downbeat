use super::*;
use crate::units::DurationExt;

fn zone(name: &str) -> IanaZone {
    IanaZone::parse(name).unwrap()
}

fn schedule(times: Times, zone: IanaZone) -> CompiledSchedule {
    CompiledSchedule {
        name: "test".into(),
        task: "test",
        times,
        zone,
        input: Value::Null,
        on: None,
        special_times: Vec::new(),
        unless_already_done: false,
        date_picker: None,
        window: ScheduleWindow::default(),
    }
}

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

fn local_times(occurrences: &[Occurrence]) -> Vec<String> {
    occurrences.iter().map(|o| o.local.strftime("%m-%d %H:%M").to_string()).collect()
}

fn utc_times(occurrences: &[Occurrence]) -> Vec<String> {
    occurrences.iter().map(|o| o.at.strftime("%m-%d %H:%M").to_string()).collect()
}

fn new_york_every(on: &str, interval: Duration) -> Vec<Occurrence> {
    let s = schedule(Times::Every { interval }, zone("America/New_York"));
    s.occurrences_on(date(on), &s.times)
}

#[test]
fn every_on_short_and_long_dst_days_counts_elapsed_time_from_local_midnight() {
    let short = new_york_every("2026-03-08", 6.hours());
    assert_eq!(utc_times(&short), ["03-08 05:00", "03-08 11:00", "03-08 17:00", "03-08 23:00"]);
    assert_eq!(local_times(&short), ["03-08 00:00", "03-08 07:00", "03-08 13:00", "03-08 19:00"]);

    let long = new_york_every("2026-11-01", 6.hours());
    assert_eq!(utc_times(&long), ["11-01 04:00", "11-01 10:00", "11-01 16:00", "11-01 22:00", "11-02 04:00"]);
    assert_eq!(local_times(&long), ["11-01 00:00", "11-01 05:00", "11-01 11:00", "11-01 17:00", "11-01 23:00"]);
}

#[test]
fn daily_times_and_clock_changes() {
    let s = schedule(Times::DailyAt(vec![crate::time!("07:33")]), zone("Asia/Kolkata"));
    assert_eq!(s.occurrences_on(date("2026-11-20"), &s.times)[0].at.to_string(), "2026-11-20T02:03:00Z");

    // Clocks moved from 02:00 to 03:00 on 2026-03-08 in New York.
    let s = schedule(Times::DailyAt(vec![crate::time!("02:30")]), zone("America/New_York"));
    assert_eq!(local_times(&s.occurrences_on(date("2026-03-08"), &s.times)), ["03-08 03:00"]);

    // Clocks moved back from 02:00 EDT to 01:00 EST on 2026-11-01; resolves to the earlier instant.
    let s = schedule(Times::DailyAt(vec![crate::time!("01:30")]), zone("America/New_York"));
    let occurrences = s.occurrences_on(date("2026-11-01"), &s.times);
    assert_eq!(occurrences.len(), 1);
    assert_eq!(occurrences[0].at.to_string(), "2026-11-01T05:30:00Z");

    let s = schedule(Times::Every { interval: 6.hours() }, zone("Asia/Kolkata"));
    assert_eq!(
        local_times(&s.occurrences_on(date("2026-11-20"), &s.times)),
        ["11-20 00:00", "11-20 06:00", "11-20 12:00", "11-20 18:00"]
    );
}

fn stepped_through_the_day(s: &CompiledSchedule, on: Date) -> Vec<Occurrence> {
    let instants: Vec<Timestamp> = match &s.times {
        Times::DailyAt(times) => times.iter().map(|time| s.zone.resolve(on.to_datetime(*time))).collect(),
        Times::Every { interval } => {
            let midnight = s.zone.resolve(on.to_datetime(Time::MIN));
            let next = s.zone.resolve(on.tomorrow().unwrap_or(on).to_datetime(Time::MIN));
            let step = SignedDuration::try_from((*interval).max(Duration::from_secs(1))).unwrap_or(SignedDuration::MAX);
            std::iter::successors(Some(midnight), move |at| at.checked_add(step).ok())
                .take_while(|at| *at < next)
                .collect()
        }
    };
    let mut occurrences: Vec<Occurrence> =
        instants.into_iter().map(|at| Occurrence { at, local: s.zone.local(at), date: on }).collect();
    occurrences.sort_by_key(|occurrence| occurrence.at);
    occurrences.dedup_by_key(|occurrence| occurrence.at);
    occurrences
}

#[test]
fn day_times_counts_bounds_and_iterators_match_stepped_reference() {
    let new_york = zone("America/New_York");
    let kolkata = zone("Asia/Kolkata");
    let schedules = [
        schedule(Times::Every { interval: 1.seconds() }, new_york.clone()),
        schedule(Times::Every { interval: Duration::from_millis(1500) }, IanaZone::UTC),
        schedule(Times::Every { interval: 7.seconds() }, kolkata.clone()),
        schedule(Times::Every { interval: 90.minutes() }, new_york.clone()),
        schedule(Times::Every { interval: 25.hours() }, new_york.clone()),
        schedule(Times::Every { interval: Duration::MAX }, new_york.clone()),
        schedule(
            Times::DailyAt(vec![
                crate::time!("23:59"),
                crate::time!("01:30"),
                crate::time!("02:30"),
                crate::time!("02:45"),
            ]),
            new_york,
        ),
        schedule(Times::DailyAt(vec![crate::time!("07:33"), crate::time!("23:10")]), kolkata),
        schedule(Times::Every { interval: 45.minutes() }, IanaZone::UTC),
    ];
    let dates = ["2026-03-08", "2026-11-01", "2026-11-02", "2026-12-01"].map(date);
    for s in &schedules {
        for on in dates {
            let whole_day = stepped_through_the_day(s, on);
            let dt = DayTimes::new(&s.zone, on, &s.times);
            assert_eq!(dt.len(), whole_day.len());
            assert_eq!(dt.first(), whole_day.first().map(|o| o.at));
            assert_eq!(dt.last(), whole_day.last().map(|o| o.at));
            assert_eq!(s.occurrences_on(on, &s.times), whole_day);
            let midnight = jiff::tz::TimeZone::UTC.to_timestamp(on.to_datetime(Time::MIN)).unwrap()
                - SignedDuration::from_hours(24);
            for (i, minutes) in (0..3 * 24 * 60_i64).step_by(17).enumerate() {
                let at = midnight + SignedDuration::from_mins(minutes);
                for after in [at, at - SignedDuration::from_nanos(1), at + SignedDuration::from_millis(500)] {
                    let split = whole_day.partition_point(|o| o.at <= after);
                    let expected = &whole_day[split..];
                    assert_eq!(dt.count_at_or_before(after), split);
                    assert_eq!(dt.count_after(after), expected.len());
                    assert_eq!(dt.first_after(Some(after)), expected.first().map(|o| o.at));
                    assert_eq!(dt.last_at_or_before(after), split.checked_sub(1).map(|idx| whole_day[idx].at));
                    let found: Vec<_> = s.occurrences_after(on, &s.times, Some(after)).take(3).collect();
                    assert_eq!(found, expected[..expected.len().min(3)]);
                    if whole_day.len() < 2000 || i % 50 == 0 {
                        assert_eq!(s.occurrences_after(on, &s.times, Some(after)).count(), expected.len());
                    }
                }
            }
        }
    }
}

#[test]
fn schedule_window_expiry_and_panics() {
    fn at_noon(date: Date) -> jiff::civil::DateTime {
        date.to_datetime(crate::time!("12:00"))
    }
    fn panics(_date: Date) -> jiff::civil::DateTime {
        panic!("no deadline today")
    }
    let mut s = schedule(Times::DailyAt(vec![crate::time!("09:00")]), IanaZone::UTC);
    let occurrence = s.occurrences_on(crate::date!("2030-01-07"), &s.times).remove(0);
    assert_eq!(s.run_expiry(&occurrence, occurrence.date, None), Ok(None));

    s.window.finish_by = Some(crate::schedule::erase_time::<(), _>(at_noon, "finish_by function", "at_noon"));
    let noon = occurrence.at + SignedDuration::from_hours(3);
    assert_eq!(
        s.run_expiry(&occurrence, occurrence.date, Some(30.minutes())),
        Ok(Some(noon - SignedDuration::from_mins(30)))
    );
    s.window.start_within = Some(1.hours());
    assert_eq!(
        s.run_expiry(&occurrence, occurrence.date, Some(30.minutes())),
        Ok(Some(occurrence.at + SignedDuration::from_hours(1)))
    );

    s.window.start_by = Some(crate::schedule::erase_time::<(), _>(panics, "start_by function", "panics"));
    let error = crate::guard::without_panic_messages(|| s.run_expiry(&occurrence, occurrence.date, None)).unwrap_err();
    assert!(error.starts_with("schedule test's start_by function panics panicked: no deadline today"), "{error}");
}

#[test]
fn times_hash_format_and_invariance() {
    use crate::schedule::plan::times_hash;
    fn never(_date: Date) -> bool {
        false
    }
    let base = schedule(Times::DailyAt(vec![crate::time!("09:00")]), IanaZone::UTC);
    let mut other_zone = base.clone();
    other_zone.zone = zone("Asia/Kolkata");
    let other_time = schedule(Times::DailyAt(vec![crate::time!("09:01")]), IanaZone::UTC);
    assert_ne!(times_hash(&base), times_hash(&other_zone));
    assert_ne!(times_hash(&base), times_hash(&other_time));
    let mut with_a_rule = base.clone();
    with_a_rule.on = Some(OnRule::new(never));
    assert_eq!(times_hash(&base), times_hash(&with_a_rule));
    let mut with_a_window = base.clone();
    with_a_window.window.start_within = Some(6.hours());
    with_a_window.window.expire_quietly = true;
    assert_eq!(times_hash(&base), times_hash(&with_a_window));

    let daily = schedule(Times::DailyAt(vec![crate::time!("09:00"), crate::time!("17:30")]), IanaZone::UTC);
    assert_eq!(times_hash(&daily), "DailyAt([09:00:00, 17:30:00])|None|None|UTC");
    let every = schedule(Times::Every { interval: 10.minutes() }, zone("Asia/Kolkata"));
    assert_eq!(times_hash(&every), "Every { interval: 600s, window: None }|None|None|Asia/Kolkata");
}
