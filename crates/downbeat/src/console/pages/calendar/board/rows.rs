//! The board's rows: a pipeline's schedules, the times of each and what they became, the tasks that
//! start after it, and those that are off.

use jiff::civil::Date;
use maud::{Html, html};
use uuid::Uuid;

use super::super::{ROW_FIELD, SCHEDULE_FIELD, Show, View, retry, row_id, run_result, why};
use super::{Day, FORM, Line, Ticked, latest};
use crate::console::components::{breakable, duration, status_badge, with_query};
use crate::console::pages::runs::runs_of_day;
use crate::console::pages::task::task_path;
use crate::describe::link_words;
use crate::registry::FollowOn;
use crate::rpc::types::{RunStatus, ScheduleDayState};
use crate::store::chains::RunBeside;

/// What is counted of a pipeline's schedules, and of the tasks that start after one, beside what failed.
const COUNTED: [RunStatus; 4] = [RunStatus::Running, RunStatus::Queued, RunStatus::Expired, RunStatus::Cancelled];

/// A pipeline's schedules: those that run or a person turned off as rows, then those a rule turns off,
/// folded, because on a weekend or holiday they would bury the day.
pub(super) fn group(pipeline: &str, lines: &[&Line<'_>], day: Day<'_>, ticked: &Ticked<'_>, view: &View) -> Html {
    let narrowed = view.is_narrowed();
    let find = view.find.to_lowercase();
    // What was looked for is in view: a task found among those that start after a schedule, or that failed there.
    let opens = |line: &Line<'_>| match view.show {
        Show::Failed => line.follow_ons_failed() > 0,
        Show::All | Show::NoRecord | Show::Off => !line.names_itself(pipeline, &find),
    };
    let (off, rows): (Vec<&Line<'_>>, Vec<&Line<'_>>) = lines.iter().partition(|line| line.off_by_rule().is_some());
    let total = lines.len();
    let schedules = if total == 1 { "schedule" } else { "schedules" };
    html! {
        div.pipeline data-test="pipeline" {
            @if rows.is_empty() {
                details.none open[narrowed] {
                    summary {
                        b { (pipeline) }
                        span.muted { @if total > 1 { "all " (total) " " } "off · " (why_off(&off, day.date)) }
                    }
                    (off_table(&off))
                }
            } @else {
                @if rows.iter().any(|line| day.has_box(line)) {
                    input.tick type="checkbox" hidden data-ticks aria-label=(format!("Tick every schedule of {pipeline}"));
                }
                // Who turned it off has the room that its counts need.
                details.single[total == 1 && rows.iter().all(|line| line.turned_off.is_none())] open[narrowed || !view.folded || rows.iter().any(|line| line.is_row_of(view))] {
                    summary {
                        span.name {
                            b { (pipeline) }
                            span.muted { @if !off.is_empty() { (rows.len()) " of " } (total) " " (schedules) }
                        }
                        span.now data-test="pipeline-now" { (pipeline_now(&rows, day)) }
                    }
                    table.rows aria-label=(pipeline) {
                        (columns())
                        thead { tr { th { "Tick" } th { "Schedule" } th { "When" } th { "What happened" } } }
                        @for line in &rows { (row(line, day, ticked, opens(line) || line.is_row_of(view))) }
                    }
                    @if !off.is_empty() {
                        details.off open[narrowed] {
                            summary { (off.len()) " off · " (why_off(&off, day.date)) }
                            (off_table(&off))
                        }
                    }
                }
            }
        }
    }
}

/// The widths of a table's columns, so every pipeline's line up.
fn columns() -> Html {
    html! { colgroup { col.tick; col.name; col.when; col.now; } }
}

/// The reasons these schedules are off, the commonest first, with how many each when there are several.
/// A rule's reason names the date, which the page already does.
fn why_off(off: &[&Line<'_>], date: Date) -> String {
    let on_the_date = format!("{date} is ");
    let mut reasons: Vec<(&str, usize)> = Vec::new();
    for reason in off.iter().filter_map(|line| line.off_by_rule()) {
        let reason = reason.strip_prefix(&on_the_date).unwrap_or(reason);
        match reasons.iter_mut().find(|(known, _)| *known == reason) {
            Some((_, count)) => *count += 1,
            None => reasons.push((reason, 1)),
        }
    }
    reasons.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    match reasons.as_slice() {
        [(reason, _)] => (*reason).to_owned(),
        several => several.iter().map(|(reason, count)| format!("{count}: {reason}")).collect::<Vec<_>>().join(" · "),
    }
}

fn off_table(off: &[&Line<'_>]) -> Html {
    html! {
        table aria-label="Schedules that are off" {
            @for line in off {
                tr data-test="day-off" {
                    td.name { a href=(task_path(&line.day.task)) { (line.schedule) } }
                    td.text { (line.off_by_rule().unwrap_or_default()) }
                }
            }
        }
    }
}

/// What a pipeline's schedules became, in counts.
fn pipeline_now(rows: &[&Line<'_>], day: Day<'_>) -> Html {
    let failed = rows.iter().filter(|line| line.failed()).count();
    let upcoming: u32 = rows.iter().map(|line| line.upcoming()).sum();
    let mut parts = Vec::new();
    if failed > 0 {
        parts.push(status_badge(RunStatus::Failed, Some(failed)));
    }
    for status in COUNTED {
        let count = rows.iter().filter(|line| line.has(status)).count();
        if count > 0 {
            parts.push(status_badge(status, Some(count)));
        }
    }
    if upcoming > 0 && day.date == day.today {
        parts.push(html! { span.muted { (upcoming) " to come" } });
    }
    if parts.is_empty() && upcoming == 0 && rows.iter().all(|line| line.is_accounted_for()) {
        parts.push(html! { span.badge.ok { "all done" } });
    }
    joined(&parts)
}

/// `parts` on one line; the stylesheet widens the space between them.
fn joined(parts: &[Html]) -> Html {
    html! { @for (index, part) in parts.iter().enumerate() { @if index > 0 { " " } (part) } }
}

/// A schedule's row, and under it the tasks that start after it.
fn row(line: &Line<'_>, day: Day<'_>, ticked: &Ticked<'_>, open: bool) -> Html {
    html! {
        tbody {
            tr id=(row_id(line.schedule)) data-test="entry" {
                td.tick {
                    @if day.has_box(line) {
                        input type="checkbox" form=(FORM) name=(SCHEDULE_FIELD) value=(line.schedule)
                            checked[ticked.schedules.contains(&line.schedule)] aria-label=(format!("Tick {}", line.schedule));
                    }
                }
                td.name {
                    div.cell {
                        a href=(task_path(&line.day.task)) title=(line.schedule) data-test="schedule" { (line.schedule) }
                        @if line.day.paused { span.tag.wait { "paused" } }
                        @if !line.follow_ons.is_empty() {
                            details.starts open[open] {
                                summary data-test="starts" title="What starts after it, as its latest run left it" {
                                    "starts " (line.follow_ons.len())
                                    @if line.follow_ons_failed() > 0 {
                                        " · " span.bad { (line.follow_ons_failed()) " failed" }
                                    }
                                    @for status in COUNTED {
                                        @let count = line.follow_ons_in(status);
                                        @if count > 0 { " · " (count) " " (status.as_str()) }
                                    }
                                }
                            }
                        }
                    }
                }
                td.when { (times(line, day)) }
                td.now data-test="counts" { div.cell { (became(line, day)) } }
            }
            @for (follow_on, run) in &line.follow_ons {
                (follow_on_row(line.schedule, follow_on, run.as_ref(), day))
            }
        }
    }
}

/// When the schedule fires, linking to each occurrence when there are several.
fn times(line: &Line<'_>, day: Day<'_>) -> Html {
    let ScheduleDayState::Runs { occurrences, first, last, .. } = &line.day.day else { return html! {} };
    let last = day.clock.short_on(*last, day.clock.date(*first));
    let first = day.clock.short_on(*first, day.date);
    let each = with_query(day.address, SCHEDULE_FIELD, Some(line.schedule));
    html! {
        @match occurrences {
            1 => { (first) }
            count => {
                a href=(each) data-test="show-each" title="Each occurrence" {
                    @if *count == 2 { (first) ", " (last) } @else { (count) "× " (first) "–" (last) }
                }
            }
        }
    }
}

/// What the schedule's occurrences became: the latest, how many ended otherwise, and what is to come;
/// and who turned the rest of the date off, with the way back.
fn became(line: &Line<'_>, day: Day<'_>) -> Html {
    let mut parts = Vec::new();
    if let Some(run) = latest(&line.day) {
        parts.push(run_result(run, day.clock, day.date));
    }
    // A row turned off keeps the room for who did and why; its times lead to each run.
    if let ScheduleDayState::Runs { occurrences, first, outcomes, no_run, upcoming, latest, latest_retried_by, .. } =
        &line.day.day
        && line.turned_off.is_none()
    {
        if let Some(who) = latest_retried_by {
            parts.push(html! { span.muted { "retried by " (short_name(who)) } });
        }
        for outcome in outcomes.iter().filter(|outcome| outcome.status != RunStatus::Succeeded) {
            let shown = u32::from(latest.as_ref().is_some_and(|run| run.status == outcome.status));
            let others = usize::try_from(outcome.count.saturating_sub(shown)).unwrap_or(usize::MAX);
            if others > 0 {
                let badge = status_badge(outcome.status, Some(others));
                parts.push(if outcome.status == RunStatus::Failed {
                    html! { a href=(runs_of_day(day.zone, &line.day.task, RunStatus::Failed, day.date)) data-test="failures" title="The task's failed runs that day" { (badge) } }
                } else {
                    badge
                });
            }
        }
        if *no_run > 0 {
            parts.push(html! { span.muted.nowrap { @if *occurrences > 1 { (no_run) " " } "had no run" } });
        }
        if *upcoming > 0 && day.date == day.today {
            parts.push(html! {
                span.muted.nowrap {
                    @if *occurrences == 1 { "in " (duration((*first - day.now).as_secs())) } @else { (upcoming) " to come" }
                }
            });
        }
        // Last, as it may be long and be cut short.
        if let Some(why) = latest.as_ref().and_then(why) {
            parts.push(html! { span.muted title=(&why) { (&why) } });
        }
    }
    html! {
        span.became { (joined(&parts)) }
        @if let Some(turned_off) = &line.turned_off {
            span.tag.wait { "turned off" }
            span.why.muted data-test="turned-off" title=(format!("{}, by {}", turned_off.note, turned_off.created_by)) {
                (short_name(&turned_off.created_by)) ": " (turned_off.note)
            }
            @if day.can_remove_override(line) {
                button form=(FORM) formaction=(format!("/calendar/overrides/{}/remove", turned_off.override_id))
                    data-test="remove-override" aria-label=(format!("Turn back on {}…", line.schedule)) { "Turn back on…" }
            }
        } @else if day.can_retry_main(line) && let Some(run) = latest(&line.day) {
            (retry_button(run.run_id, line.schedule, line.schedule))
        }
    }
}

/// A person as a row names them: without their email's domain.
fn short_name(who: &str) -> &str {
    who.split('@').next().unwrap_or_default()
}

/// Retries this run of `what`, coming back to the row of `schedule`.
fn retry_button(run: Uuid, schedule: &str, what: &str) -> Html {
    html! {
        button form=(FORM) formaction=(retry::address(run)) name=(ROW_FIELD) value=(schedule) data-test="retry"
            aria-label=(format!("Retry {what}…")) { "Retry…" }
    }
}

/// A task that starts after `schedule`'s: on what condition, and what it became.
fn follow_on_row(schedule: &str, follow_on: &FollowOn<'_>, run: Option<&RunBeside>, day: Day<'_>) -> Html {
    // Deeper ones keep the last indent, so a long chain does not push the names out of the column.
    let depth = format!("cell depth-{}", follow_on.depth.min(4));
    html! {
        tr.follow-on data-test="follow-on" {
            td.tick {}
            td.name { div class=(depth) { a href=(task_path(follow_on.task)) title=(follow_on.task) { (breakable(follow_on.task)) } } }
            td.when.muted { (link_words(follow_on.parent, follow_on.link)) }
            td.now {
                div.cell {
                    span.became {
                        @match run {
                            Some(run) => {
                                (status_badge(run.status, None))
                                " " a href=(format!("/runs/{}", run.run_id)) { (day.clock.short_on(run.at, day.date)) }
                            }
                            None => { span.muted { "not started" } }
                        }
                    }
                    @if day.can_retry_follow_on(follow_on, run) && let Some(run) = run {
                        (retry_button(run.run_id, schedule, follow_on.task))
                    }
                }
            }
        }
    }
}
