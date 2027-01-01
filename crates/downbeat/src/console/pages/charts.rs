//! The console's charts, drawn as SVG on the server: the last 24 hours with the next 12, a task's days in one
//! row of a list, and its days against a ceiling. States are told apart by shape as well as colour: what is done
//! is a solid bar, trouble that was put right an outline, what is not done a square, and nothing a dash.
//!
//! What a bar stands for is said when it is pointed at or, when there is something in it, reached with the
//! keyboard (`keys.js` moves between the bars of a chart with the arrow keys). Sizes are SVG attributes, because
//! the console allows no inline style.

mod history;

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use maud::{Html, html};

pub(crate) use self::history::history;
use super::runs::ended_between;
use super::{count, why_ended};
use crate::console::components::{Clock, about, day_name, path_segment, with_query};
use crate::operations::day_state::DayState;
use crate::operations::overview::half_hours::{self, HalfHour};
use crate::operations::overview::standing::{DayBar, last_days};
use crate::operations::overview::worth_improving::{Part, is_near};
use crate::rpc::types::RunStatus;
use crate::units::format_duration;

/// A bar's box opens to the right of one near the start of its chart, and to the left of one near its end.
fn side(nth: usize, of: usize) -> Option<&'static str> {
    match nth * 9 / of.max(1) {
        0..3 => Some("left"),
        6.. => Some("right"),
        _ => None,
    }
}

#[expect(clippy::cast_precision_loss, reason = "a place in a chart of a few dozen bars")]
fn percent(nth: usize, shift: f64, of: usize) -> String {
    format!("{:.2}%", (nth as f64 + shift) * 100.0 / of as f64)
}

/// The height of a bar of `value`, where `most` is `full` pixels high. It is never less than `least`.
fn height(value: f64, most: f64, least: i64, full: i64) -> i64 {
    #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "pixels")]
    let tall = (value / most.max(f64::MIN_POSITIVE) * full as f64).round() as i64;
    tall.clamp(least, full)
}

/// A half hour's bars, one on the other: what ran, what no server started, what is to start. Each with its top
/// and its height.
fn stacked(one: &HalfHour, most: i64) -> Vec<(&'static str, i64, i64)> {
    /// Where the bars stand, and how tall the tallest is.
    const BASE: i64 = 62;
    const TALL: i64 = 58;
    let mut top = BASE;
    [("ran", one.ran), ("missed", one.missed), ("next", one.to_start)]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(class, count)| {
            let tall = height(whole(count), whole(most), 4, TALL);
            top -= tall;
            (class, top, tall)
        })
        .collect()
}

/// What ran in the last 24 hours and what is to start in the next 12, a bar a half hour.
pub(crate) fn beat(half_hours: &[HalfHour], clock: Clock<'_>, now: Timestamp) -> Html {
    let bars = half_hours.len();
    let sum = |of: fn(&HalfHour) -> i64| half_hours.iter().map(of).sum::<i64>();
    let (ran, wrong) = (sum(|one| one.ran), sum(|one| one.went_wrong));
    let (missed, to_start) = (sum(|one| one.missed), sum(|one| one.to_start));
    let most = half_hours.iter().map(|one| one.ran + one.missed + one.to_start).max().unwrap_or(0).max(1);
    let past = usize::try_from(half_hours::PAST).unwrap_or(0);
    let said = [
        Some(format!("Last 24 hours: {ran} ran")),
        (wrong > 0).then(|| format!("{wrong} went wrong")),
        (missed > 0).then(|| format!("{missed} did not start")),
        Some(format!("next 12 hours: {to_start} to start")),
    ];
    let said = said.into_iter().flatten().collect::<Vec<_>>().join(", ");
    html! {
        div.beat data-test="beat" {
            div.beat-head {
                span {
                    b { "Last 24 hours" } span data-test="ran" { (ran) @if ran == 1 { " run" } @else { " runs" } }
                    @if wrong > 0 { " · " span.bad data-test="went-wrong" { (wrong) " went wrong" } }
                    @if missed > 0 { " · " span.bad.hollow data-test="did-not-start" { (missed) " did not start" } }
                }
                span.to-come {
                    span { b { "Next 12 hours" } span data-test="to-start" { (to_start) " to start" } }
                    a.quiet-link href="/calendar" id="beat-calendar" { "Calendar" }
                }
            }
            div.beat-box {
                svg width="100%" height="100" role="img" aria-label=(said) {
                    @for (nth, one) in half_hours.iter().enumerate() {
                        @for (class, y, tall) in stacked(one, most) {
                            rect class=(class) x=(percent(nth, 0.19, bars)) y=(y) width=(percent(0, 0.62, bars)) height=(tall) rx="1.5" {}
                        }
                        @if one.went_wrong > 0 {
                            // Taller when much went wrong at once.
                            rect.wrong x=(percent(nth, 0.5, bars)) y="67" width="7" height=(if one.went_wrong >= 5 { 14 } else { 7 }) rx="2" transform="translate(-3.5)" {}
                        }
                    }
                    line.base x1="0" x2="100%" y1="62.5" y2="62.5" {}
                    @for (nth, label, is_day) in hours(half_hours, clock, past) {
                        text class=(if is_day { "day" } else { "hour" }) x=(percent(nth, 0.0, bars)) y="94" { (label) }
                    }
                    line.now x1=(percent(past, 0.0, bars)) x2=(percent(past, 0.0, bars)) y1="-4" y2="80" {}
                    text.now x=(percent(past, 0.0, bars)) y="94" text-anchor="middle" { "now" }
                }
                div.each.n72 data-bars {
                    @for (nth, one) in half_hours.iter().enumerate() {
                        a class=[side(nth, bars)] href=[half_hour_link(one, clock, now)] id=(format!("half-hour-{}", one.from.as_second())) {
                            span.tip { (half_hour_said(one, clock, now)) }
                        }
                    }
                }
            }
        }
    }
}

#[expect(clippy::cast_precision_loss, reason = "run counts are far below 2^52")]
fn whole(count: i64) -> f64 {
    count as f64
}

/// The hours written under the half hours: every third, midnight as its date. None where "now" is.
fn hours(half_hours: &[HalfHour], clock: Clock<'_>, past: usize) -> Vec<(usize, String, bool)> {
    const EVERY: i64 = 3 * 60;
    let labelled = |(nth, one): (usize, &HalfHour)| {
        let local = clock.local(one.from);
        let minutes = i64::from(local.hour()) * 60 + i64::from(local.minute());
        // The third hour that falls in this half hour, which need not start on one: a zone may be 45 minutes off.
        let hour = (minutes + EVERY - 1) / EVERY * EVERY;
        // A label starts at its hour and "now" is centred, so one before it needs more room.
        let is_near_now = (past.saturating_sub(5) + 1..past + 3).contains(&nth);
        if hour >= minutes + 30 || is_near_now || nth + 3 > half_hours.len() {
            return None;
        }
        let is_day = hour % (24 * 60) == 0;
        let label = if is_day {
            clock.date(one.until()).strftime("%a %-d").to_string()
        } else {
            format!("{:02}:00", hour / 60)
        };
        Some((nth, label, is_day))
    };
    half_hours.iter().enumerate().filter_map(labelled).collect()
}

/// The runs that ended in a half hour, or the calendar of its day when none did. None for one with nothing in it.
fn half_hour_link(one: &HalfHour, clock: Clock<'_>, now: Timestamp) -> Option<String> {
    if one.from > now || one.ran == 0 {
        let day = clock.date(one.from).to_string();
        return (one.to_start + one.missed > 0).then(|| with_query("/calendar", "date", Some(&day)));
    }
    Some(ended_between("/runs", clock.zone(), one.from, Some(one.until())))
}

fn half_hour_said(one: &HalfHour, clock: Clock<'_>, now: Timestamp) -> Html {
    let nothing = one.ran + one.missed + one.to_start == 0;
    html! {
        b { (clock.short(one.from, now)) " to " (clock.local(one.until()).strftime("%H:%M").to_string()) }
        @if one.ran > 0 {
            span.line { (one.ran) " ran" @if one.went_wrong > 0 { ", " span.b { (one.went_wrong) " went wrong" } } }
        }
        @for (task, reason) in &one.failed {
            span.line.n { (task) }
            @if let Some(reason) = why_ended(RunStatus::Failed, reason) { span.line.m { (cut(&reason)) } }
        }
        @if one.missed > 0 { span.line.b { (one.missed) " did not start: no server was up." } }
        @if one.to_start > 0 { span.line { (one.to_start) " to start" } }
        @if nothing { span.line.m { @if one.from > now { "Nothing is to start." } @else { "Nothing ran." } } }
        @if let Some(link) = half_hour_link(one, clock, now) {
            span.line.go { @if link.starts_with("/runs") { "Open these runs" } @else { "Open the calendar" } }
        }
    }
}

/// A reason short enough for a box. The whole of it is on the run's page.
fn cut(reason: &str) -> String {
    const MOST: usize = 160;
    match reason.char_indices().nth(MOST) {
        Some((end, _)) => format!("{}…", reason[..end].trim_end()),
        None => reason.to_owned(),
    }
}

/// How wide a day of a [`strip`] is, with the space after it.
const STRIP_EACH: usize = 8;

/// A task's days in a row of a list, oldest first, each as tall as it took.
pub(crate) fn strip(task: &str, days: &[DayBar<'_>], today: Date) -> Html {
    strip_of(task, days, |day, x, bar| {
        html! {
            g {
                title { (day_name(day.date, today)) ": " (state_word(day)) }
                rect.room x=(x) y="0" width=(STRIP_EACH) height="20" {}
                (bar)
            }
        }
    })
}

/// The same without a word for each day, for where none can be pointed at.
pub(crate) fn plain_strip(task: &str, days: &[DayBar<'_>]) -> Html {
    strip_of(task, days, |_, _, bar| bar)
}

/// `shown` puts a day's bar, at its place, on the chart.
fn strip_of<'a>(task: &str, days: &[DayBar<'a>], shown: impl Fn(&DayBar<'a>, usize, Html) -> Html) -> Html {
    let took = |day: &DayBar<'_>| day.counted.and_then(|counted| counted.median_seconds);
    let most = days.iter().filter_map(took).fold(0.0, f64::max);
    html! {
        svg.spark width=(days.len() * STRIP_EACH) height="20" role="img" aria-label=(format!("{task}, {}", in_short(days))) {
            @for (nth, day) in days.iter().enumerate() {
                @let x = nth * STRIP_EACH;
                @let tall = took(day).map_or(14, |seconds| height(seconds, most, 8, 20));
                (shown(day, x, html! {
                    @match day.state {
                        DayState::Done => rect.done x=(format!("{x}.5")) y=(20 - tall) width="5" height=(tall) rx="1" {},
                        DayState::HadTrouble => rect.trouble x=(x + 1) y=(20 - tall + 1) width="4" height=(tall - 2) rx="1" {},
                        DayState::NotDone => rect.lost x=(format!("{x}.5")) y="14" width="5" height="6" rx="1" {},
                        DayState::Cancelled => rect.nothing x=(format!("{x}.5")) y="16" width="5" height="4" rx="1" {},
                        DayState::UnderWay => rect.running x=(format!("{x}.5")) y="6" width="5" height="14" rx="1" {},
                        DayState::Nothing => rect.nothing x=(format!("{x}.5")) y="18.5" width="5" height="1.5" {},
                    }
                }))
            }
        }
    }
}

/// How the days went, for who cannot see them.
fn in_short(days: &[DayBar<'_>]) -> String {
    let of = |state: DayState| days.iter().filter(|day| day.state == state).count();
    let parts =
        [(of(DayState::NotDone), "not done"), (of(DayState::HadTrouble), "with trouble"), (of(DayState::Done), "done")];
    let parts: Vec<String> =
        parts.iter().filter(|(days, _)| *days > 0).map(|(days, word)| format!("{days} {word}")).collect();
    let parts = if parts.is_empty() { "no runs".to_owned() } else { parts.join(", ") };
    format!("the last {} days: {parts}", days.len())
}

/// How a day stands, in a few words.
fn state_word(day: &DayBar<'_>) -> String {
    match day.state {
        DayState::Done => "done".to_owned(),
        DayState::HadTrouble => match day.counted.map(trouble_words) {
            Some(words) if !words.is_empty() => format!("done, {}", words.join(", ")),
            _ => "done, after trouble".to_owned(),
        },
        DayState::NotDone => "not done".to_owned(),
        DayState::Cancelled => "cancelled".to_owned(),
        DayState::UnderWay => "a run is under way".to_owned(),
        DayState::Nothing => "no run".to_owned(),
    }
}

fn trouble_words(day: &crate::store::task_days::TaskDay) -> Vec<String> {
    [(day.failed, "failed"), (day.retried, "needed a retry"), (day.warned, "warned")]
        .into_iter()
        .filter(|(runs, _)| *runs > 0)
        .map(|(runs, word)| format!("{runs} {word}"))
        .collect()
}

/// What a chart of days measures, and so what its ceiling is.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Ceiling {
    /// How long the longest run took, under the time limit.
    Limit(Duration),
    /// The same under the longest of any day, in seconds, where the limit is far above it.
    Longest(f64),
    /// How many of the day's runs had this trouble, under the most runs of any day.
    Runs(Part, i64),
}

/// A bar of a chart under a ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bar {
    class: &'static str,
    tall: i64,
}

impl Ceiling {
    /// The height of the room under the ceiling.
    const PLOT: i64 = 48;

    fn words(self) -> String {
        match self {
            Ceiling::Limit(limit) => format!("{} limit", format_duration(limit)),
            Ceiling::Longest(seconds) => format!("longest {}", about(seconds)),
            Ceiling::Runs(_, 1) => "1 run a day".to_owned(),
            Ceiling::Runs(_, most) => format!("{most} runs a day"),
        }
    }

    fn bar(self, day: &DayBar<'_>) -> Bar {
        let nothing = Bar { class: "nothing", tall: 2 };
        let bar = match (self, day.counted.filter(|counted| counted.runs > 0)) {
            (_, None) => nothing,
            (Ceiling::Limit(limit), Some(counted)) => counted.longest_seconds.map_or(nothing, |seconds| Bar {
                class: if is_near(seconds, limit) { "trouble" } else { "done" },
                tall: height(seconds, limit.as_secs_f64(), 8, Self::PLOT),
            }),
            (Ceiling::Longest(most), Some(counted)) => counted
                .longest_seconds
                .map_or(nothing, |seconds| Bar { class: "done", tall: height(seconds, most, 8, Self::PLOT) }),
            (Ceiling::Runs(part, most), Some(counted)) => match part.hits(counted) {
                0 => Bar { class: "done", tall: 3 },
                // From a quarter up, so that one bad run of many still shows.
                hits => Bar {
                    class: "trouble",
                    tall: Self::PLOT / 4 + height(whole(hits), whole(most), 0, Self::PLOT * 3 / 4),
                },
            },
        };
        match day.state {
            DayState::UnderWay => Bar { class: "running", tall: bar.tall.max(8) },
            _ => bar,
        }
    }
}

/// A task's days under a ceiling, each a link to its runs.
pub(crate) fn days(task: &str, days: &[DayBar<'_>], ceiling: Ceiling, today: Date) -> Html {
    const TOP: i64 = 16;
    let base = TOP + Ceiling::PLOT;
    let bars = days.len();
    let said = format!("{task}, {}. The line is {}", in_short(days), ceiling.words());
    html! {
        div.days-box {
            svg.days width="100%" height=(base) role="img" aria-label=(said) {
                text x="0" y="10" { (ceiling.words()) }
                line.ceiling x1="0" x2="100%" y1=(format!("{TOP}.5")) y2=(format!("{TOP}.5")) {}
                (weeks(days, TOP, base))
                @for (nth, day) in days.iter().enumerate() {
                    @let Bar { class, tall } = ceiling.bar(day);
                    rect class=(class) x=(percent(nth, 0.27, bars)) y=(base - tall) width=(percent(0, 0.46, bars)) height=(tall) rx=(if tall > 3 { 2 } else { 1 }) {}
                }
                line.base x1="0" x2="100%" y1=(format!("{base}.5")) y2=(format!("{base}.5")) {}
                // On a phone the table has no head to name the days.
                @if let Some(first) = days.first() {
                    text.inner x="0" y=(base + 14) { (day_name(first.date, today)) }
                    text.inner x="100%" y=(base + 14) text-anchor="end" { "today" }
                }
            }
            (each_day(task, days, ceiling, today))
        }
    }
}

/// A line where each week begins.
fn weeks(days: &[DayBar<'_>], top: i64, base: i64) -> Html {
    html! {
        @for nth in mondays(days.iter().map(|day| day.date)) {
            line.week x1=(percent(nth, 0.0, days.len())) x2=(percent(nth, 0.0, days.len())) y1=(top) y2=(base) {}
        }
    }
}

/// The box over each day's bar: what the day was, and the link to its runs.
fn each_day(task: &str, days: &[DayBar<'_>], ceiling: Ceiling, today: Date) -> Html {
    let bars = days.len();
    html! {
        div class=(format!("each n{bars}")) data-bars {
            @for (nth, day) in days.iter().enumerate() {
                @let link = day.counted.is_some().then(|| runs_for(task, day.date));
                a class=[side(nth, bars)] href=[link.as_deref()] id=(format!("day-{}-{}", path_segment(task), day.date)) {
                    span.tip { (day_said(day, ceiling, today)) @if link.is_some() { span.line.go { "Open these runs" } } }
                }
            }
        }
    }
}

/// The names of the last `days` days over or under their bars: the first, the Mondays, and today, where there is
/// room.
pub(crate) fn days_axis(today: Date, days: i64) -> Html {
    let dates: Vec<Date> = last_days(today, days).collect();
    let (bars, mondays) = (dates.len(), mondays(dates.iter().copied()));
    let starts_with_one = mondays.iter().any(|nth| *nth < 3);
    // Beside today there is room for none, and on a narrow screen not for one close to it.
    let named = mondays.into_iter().chain((!starts_with_one).then_some(0)).filter(|nth| nth + 3 < bars);
    // On a phone a name is as wide as a fifth of the chart.
    let is_crowded = |nth: usize| nth + bars / 5 >= bars;
    html! {
        svg.axis width="100%" height="20" aria-hidden="true" {
            @for nth in named {
                text.late[nth + 4 >= bars].crowded[is_crowded(nth)].early[nth == 0] x=(percent(nth, 0.0, bars)) y="14" { (dates[nth].strftime("%a %-d").to_string()) }
            }
            text.today x="100%" y="14" text-anchor="end" { "today" }
        }
    }
}

/// Which of the days are Mondays, by their place.
fn mondays(days: impl Iterator<Item = Date>) -> Vec<usize> {
    let is_monday = |(_, day): &(usize, Date)| day.weekday() == Weekday::Monday;
    days.enumerate().filter(is_monday).map(|(nth, _)| nth).collect()
}

/// The runs of a task for a day.
pub(crate) fn runs_for(task: &str, date: Date) -> String {
    with_query(&with_query("/runs", "task", Some(task)), "for_date", Some(&date.to_string()))
}

/// Everything a day's box says: how it stands, how many runs, how long, and why it went wrong.
fn day_said(day: &DayBar<'_>, ceiling: Ceiling, today: Date) -> Html {
    let reason = day
        .latest
        .filter(|_| day.state == DayState::NotDone)
        .and_then(|run| why_ended(run.status, run.reason.as_deref()?))
        .or_else(|| why_ended(RunStatus::Failed, day.failure?.reason.as_deref()?));
    html! {
        b { (day_name(day.date, today)) }
        @match day.state {
            DayState::NotDone => span.line.b { "Not done" },
            DayState::Cancelled => span.line { "Cancelled" },
            DayState::UnderWay => span.line { "A run is under way" },
            DayState::Nothing => span.line.m { "No run" },
            DayState::Done | DayState::HadTrouble => {},
        }
        @if let Some(counted) = day.counted.filter(|counted| counted.runs > 0) {
            span.line {
                (count(usize::try_from(counted.runs).unwrap_or(usize::MAX), "run", "runs"))
                @for words in trouble_words(counted) { ", " span.w { (words) } }
            }
            @if let Some(longest) = counted.longest_seconds {
                span.line {
                    @match counted.median_seconds.filter(|_| counted.runs > 1) {
                        Some(median) => { "Usually " (about(median)) ", the longest " (about(longest)) },
                        None => { "Took " (about(longest)) },
                    }
                    @if let Ceiling::Limit(limit) = ceiling { " of its " (format_duration(limit)) " limit" }
                }
            }
        }
        @if let Some(reason) = reason { span.line.m { (cut(&reason)) } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::task_days::TaskDay;
    use crate::zone::IanaZone;

    fn counted(runs: i64, failed: i64) -> TaskDay {
        TaskDay {
            task_name: "prices".to_owned(),
            for_date: jiff::civil::date(2030, 1, 7),
            runs,
            failed,
            retried: 0,
            warned: 0,
            tried: None,
            longest_seconds: Some(290.0),
            median_seconds: Some(120.0),
        }
    }

    fn bar(state: DayState, counted: Option<&TaskDay>) -> DayBar<'_> {
        DayBar { date: jiff::civil::date(2030, 1, 7), state, latest: None, counted, failure: None }
    }

    fn half_hour(from: &str) -> HalfHour {
        HalfHour { from: from.parse().unwrap(), ran: 0, went_wrong: 0, missed: 0, to_start: 0, failed: Vec::new() }
    }

    #[test]
    fn one_bad_run_of_many_still_shows_and_a_day_without_runs_is_a_dash() {
        let (one_of_many, all, none_failed) = (counted(900, 1), counted(900, 900), counted(900, 0));
        let failed = Ceiling::Runs(Part::Recovers, 900);
        let tall = |day| failed.bar(&bar(DayState::HadTrouble, Some(day))).tall;
        assert_eq!((tall(&one_of_many), tall(&all)), (Ceiling::PLOT / 4, Ceiling::PLOT));
        assert_eq!(failed.bar(&bar(DayState::Done, Some(&none_failed))), Bar { class: "done", tall: 3 });
        assert_eq!(failed.bar(&bar(DayState::Nothing, None)).class, "nothing");
    }

    #[test]
    fn a_time_over_three_quarters_of_the_limit_is_trouble_and_never_passes_the_ceiling() {
        let day = counted(1, 0);
        let class =
            |minutes: u64| Ceiling::Limit(Duration::from_secs(minutes * 60)).bar(&bar(DayState::Done, Some(&day)));
        assert_eq!(class(10).class, "done");
        assert_eq!(class(6).class, "trouble");
        assert_eq!(class(1).tall, Ceiling::PLOT, "a limit that was lowered since");
    }

    #[test]
    fn every_day_has_a_bar_that_says_what_it_was() {
        let day = counted(3, 1);
        let bars = [bar(DayState::HadTrouble, Some(&day)), bar(DayState::NotDone, None), bar(DayState::Nothing, None)];
        let today = jiff::civil::date(2030, 1, 7);
        let row = strip("prices", &bars, today).into_string();
        assert_eq!(row.matches("<title>").count(), 3);
        assert!(row.contains("Today: done, 1 failed") && row.contains("Today: not done"), "{row}");
        assert!(row.contains("prices, the last 3 days: 1 not done, 1 with trouble"), "{row}");
        let chart = days("prices", &bars, Ceiling::Runs(Part::Recovers, 3), today).into_string();
        assert_eq!(chart.matches("class=\"tip\"").count(), 3);
        assert!(chart.contains("Usually 2m, the longest 4m 50s"), "{chart}");
        assert!(chart.contains("/runs?task=prices&amp;for_date=2030-01-07"), "{chart}");
    }

    #[test]
    fn a_tasks_last_days_stand_under_its_limit_once_a_run_took_half_of_it() {
        let day = counted(1, 0);
        let bars = [
            bar(DayState::Done, Some(&day)),
            bar(DayState::NotDone, None),
            bar(DayState::HadTrouble, Some(&day)),
            bar(DayState::Nothing, None),
        ];
        let today = jiff::civil::date(2030, 1, 7);
        let under = |minutes: u64| {
            history("prices", &bars, Some(Duration::from_secs(minutes * 60)), Some(90), today).into_string()
        };
        assert!(under(9).contains(">9m limit<") && under(10).contains(">longest 4m 50s<"));
        assert!(under(10).contains("usually 1m 30s · limit 10m"), "the limit is said all the same");
        assert!(under(6).contains("1 of them close to the limit") && under(9).contains("1 of them with trouble"));
        let chart = under(9);
        let of = |class: &str| chart.matches(&format!("rect class=\"{class}\"")).count();
        assert_eq!(["done", "trouble", "gap", "lost", "nothing"].map(of), [1, 1, 1, 1, 1], "{chart}");
        let idle = [bar(DayState::Nothing, None)];
        assert!(history("prices", &idle, None, None, today).into_string().is_empty(), "it never ran");
    }

    #[test]
    fn hours_are_named_where_the_zone_has_them() {
        let past = 6;
        for (zone, first, named) in [
            ("UTC", "2030-01-06T21:00:00Z", vec![(0, "21:00"), (12, "03:00")]),
            // Its hours start at a quarter past the half hours that are counted.
            ("Asia/Kathmandu", "2030-01-06T18:00:00Z", vec![(0, "Mon 7"), (12, "06:00")]),
        ] {
            let zone = IanaZone::parse(zone).unwrap();
            let first: Timestamp = first.parse().unwrap();
            let shown: Vec<HalfHour> = (0..18)
                .map(|nth| half_hour(&(first + jiff::SignedDuration::from_mins(30 * nth)).to_string()))
                .collect();
            let hours = hours(&shown, Clock::new(&zone), past);
            let hours: Vec<(usize, &str)> = hours.iter().map(|(nth, label, _)| (*nth, label.as_str())).collect();
            assert_eq!(hours, named, "none where now is");
        }
    }
}
