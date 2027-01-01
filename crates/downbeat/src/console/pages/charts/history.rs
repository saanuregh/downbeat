//! A task's last days over its recent runs: how each stands, and how long the longest of its runs took.

use std::time::Duration;

use jiff::civil::Date;
use maud::{Html, html};

use super::{Bar, Ceiling, DayBar, days_axis, each_day, height, in_short, percent, weeks};
use crate::console::components::duration;
use crate::operations::day_state::DayState;
use crate::operations::overview::worth_improving::is_near;
use crate::units::format_duration;

/// The room for the bars, under the line that names their ceiling.
const PLOT: i64 = 80;
const TOP: i64 = 16;
const BASE: i64 = TOP + PLOT;

/// The days of a task, each a link to its runs, under its time limit when a run took half of it, and under the longest
/// of them otherwise. `usual` is how many seconds it usually takes. Nothing for a task without a run on any of them.
pub(crate) fn history(
    task: &str,
    days: &[DayBar<'_>],
    limit: Option<Duration>,
    usual: Option<i64>,
    today: Date,
) -> Html {
    if days.iter().all(|day| day.state == DayState::Nothing) {
        return html! {};
    }
    let longest = days.iter().filter_map(took).fold(0.0, f64::max);
    let limit_shown = limit.filter(|limit| longest * 2.0 >= limit.as_secs_f64());
    let ceiling = limit_shown.map_or(Ceiling::Longest(longest), Ceiling::Limit);
    let most = limit_shown.map_or(longest, |limit| limit.as_secs_f64());
    let bars = days.len();
    let of = |state: DayState| days.iter().filter(|day| day.state == state).count();
    let (lost, trouble) = (of(DayState::NotDone), of(DayState::HadTrouble));
    let done = of(DayState::Done) + trouble;
    let near = limit.map_or(0, |limit| {
        days.iter()
            .filter(|day| day.state == DayState::HadTrouble && took(day).is_some_and(|s| is_near(s, limit)))
            .count()
    });
    let figures = [
        usual.map(|usual| format!("usually {}", duration(usual))),
        limit.map(|limit| format!("limit {}", format_duration(limit))),
    ];
    let said = format!("{task}, {}", in_short(days));
    html! {
        section.history data-test="history" {
            div.history-head {
                b { "Last " (bars) " days" }
                span data-test="days-done" { (done) @if done == 1 { " day done" } @else { " days done" } }
                @if trouble > 0 {
                    span.near data-test="days-troubled" {
                        (trouble) " of them " @if near == trouble { "close to the limit" } @else { "with trouble" }
                    }
                }
                @if lost > 0 { span.lost data-test="days-lost" { (lost) " not done" } }
                span.usual { (figures.into_iter().flatten().collect::<Vec<_>>().join(" · ")) }
            }
            div.days-box {
                svg.days width="100%" height=(BASE + 14) role="img" aria-label=(said) {
                    @if longest > 0.0 {
                        text x="0" y="10" { (ceiling.words()) }
                        line.ceiling x1="0" x2="100%" y1=(format!("{TOP}.5")) y2=(format!("{TOP}.5")) {}
                    }
                    (weeks(days, TOP, BASE))
                    @for (nth, day) in days.iter().enumerate() {
                        @let Bar { class, tall } = bar(day, most);
                        rect class=(class) x=(percent(nth, 0.27, bars)) y=(BASE - tall) width=(percent(0, 0.46, bars)) height=(tall) rx=(if tall > 3 { 2 } else { 1 }) {}
                        @if day.state == DayState::NotDone {
                            rect.lost x=(percent(nth, 0.5, bars)) y=(BASE + 5) width="7" height="7" rx="2" transform="translate(-3.5)" {}
                        }
                    }
                    line.base x1="0" x2="100%" y1=(format!("{BASE}.5")) y2=(format!("{BASE}.5")) {}
                }
                (each_day(task, days, ceiling, today))
            }
            (days_axis(today, i64::try_from(bars).unwrap_or(0)))
        }
    }
}

/// How long the longest of a day's runs took that worked on its first try, which is what a time limit is for.
fn took(day: &DayBar<'_>) -> Option<f64> {
    day.counted?.longest_seconds
}

fn bar(day: &DayBar<'_>, most: f64) -> Bar {
    // One whose every run needed another try has no such time: a short bar.
    let tall = took(day).map_or(PLOT / 4, |seconds| height(seconds, most, 8, PLOT));
    match day.state {
        DayState::Done => Bar { class: "done", tall },
        DayState::HadTrouble => Bar { class: "trouble", tall },
        DayState::UnderWay => Bar { class: "running", tall },
        // The room it leaves empty. The square under it says why.
        DayState::NotDone => Bar { class: "gap", tall: PLOT },
        DayState::Cancelled => Bar { class: "nothing", tall: 8 },
        DayState::Nothing => Bar { class: "nothing", tall: 2 },
    }
}
