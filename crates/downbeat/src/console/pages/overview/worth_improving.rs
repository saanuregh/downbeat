//! The tasks that got their work done with trouble, each with its last 14 days under a ceiling: its time limit,
//! or all of a day's runs. It says what happened, and not what to change.

use jiff::civil::Date;
use maud::{Html, html};

use super::SHOW_ALL;
use super::words::sentence_middle;
use crate::console::Page;
use crate::console::components::{about, breakable, day_name, path_segment};
use crate::console::page_header::SectionHead;
use crate::console::pages::charts::{self, Ceiling};
use crate::console::pages::task::task_path;
use crate::console::pages::{count, why_ended};
use crate::operations::overview::standing::{DayBar, TaskDays};
use crate::operations::overview::worth_improving::{Others, Part, Troubled, is_near, worth_improving};
use crate::operations::overview::{DAYS, Overview};
use crate::rpc::types::{CallEnded, RunStatus};
use crate::units::format_duration;

/// How many tasks a part shows before "Show all": the worst of them.
const ROWS: usize = 5;

/// Two parts of a row in words: how much, and of what.
pub(in crate::console::pages) type Much = (String, String);

pub(super) fn section(page: &Page, overview: &Overview, held: &TaskDays, shows_all: bool) -> Html {
    let registry = page.ops().registry();
    let not_done = overview.listed().filter(|task| task.kind.counts()).map(|task| task.task).collect();
    let (found, others) = worth_improving(registry, &held.days, &not_done);
    if found.is_empty() && others.tasks.is_empty() {
        return html! {};
    }
    let said = match found.len() {
        0 => "No task has trouble often enough to list.".to_owned(),
        tasks => format!(
            "{} work done with trouble in the last 14 days. Worst first.",
            count(tasks, "task got its", "tasks got their")
        ),
    };
    let read = format!("read at {}", page.clock().short(held.read_at, overview.now));
    html! {
        (SectionHead::new("Worth improving").fact(said).actions(html! { span.muted.read data-test="read-at" { (read) } }))
        @if !found.is_empty() {
            table.improve data-test="improve" {
                colgroup { col; col.c-much; col.c-chart; }
                thead { tr { th { "Task, and what happened" } th { "How much" } th { (charts::days_axis(overview.today, DAYS)) } } }
                @for part in Part::ALL {
                    @let tasks: Vec<&Troubled> = found.iter().filter(|troubled| troubled.part == part).collect();
                    @let shown = if shows_all { tasks.len() } else { ROWS };
                    @if !tasks.is_empty() {
                        @let (title, hint) = words(part);
                        tbody {
                            tr.group { th colspan="3" scope="colgroup" { (title) span.hint { (hint) } } }
                            @for troubled in tasks.iter().take(shown) {
                                @if let Some(task) = registry.task(troubled.task) {
                                    (row(troubled, &overview.days_of(task, held), overview.today))
                                }
                            }
                            @if tasks.len() > shown {
                                tr.rest { td colspan="3" { a href=(SHOW_ALL) id=(format!("all-{part:?}")) { (tasks.len() - shown) " more" } } }
                            }
                        }
                    }
                }
            }
        }
        (rest(&others, found.is_empty(), overview.today))
    }
}

/// A part's title, and what its trouble means.
pub(in crate::console::pages) fn words(part: Part) -> (&'static str, &'static str) {
    match part {
        Part::NearLimit => ("Close to its time limit", "A run that goes past its limit is stopped, and fails."),
        Part::Recovers => ("Fails, then recovers", "Runs failed, and later ones did the work."),
        Part::NeedsRetry => {
            ("Works only after a retry", "The first try failed and the next one worked. No alert was sent.")
        }
        Part::Warns => ("Finishes with warnings", "The work is done, but the task said something was off."),
    }
}

fn row(troubled: &Troubled, days: &[DayBar<'_>], today: Date) -> Html {
    let ceiling = match troubled.limit {
        Some(limit) => Ceiling::Limit(limit),
        None => Ceiling::Runs(troubled.part, troubled.days.iter().map(|day| day.runs).max().unwrap_or(1)),
    };
    let (much, of) = much(troubled);
    html! {
        tr data-test="improve-row" {
            td.what {
                div.top { a href=(task_path(troubled.task)) id=(format!("improve-{}", path_segment(troubled.task))) data-test="task" { (breakable(troubled.task)) } }
                div.why data-test="why" { (why(troubled, days, today)) }
            }
            td.much data-test="much" { b { (much) } span { (of) } }
            td.chart { (charts::days(troubled.task, days, ceiling, today)) }
        }
    }
}

/// "8m 40s of its 10m limit", or "9 of 14 days had failed runs".
pub(in crate::console::pages) fn much(troubled: &Troubled) -> Much {
    let days = |words: &str| (format!("{} of {}", troubled.hit_days, troubled.days.len()), format!("days {words}"));
    match troubled.part {
        Part::NearLimit => {
            let last = troubled.days.iter().rev().find_map(|day| day.longest_seconds).unwrap_or_default();
            (about(last), format!("of its {} limit", troubled.limit.map_or_default(format_duration)))
        }
        Part::Recovers => days("had failed runs"),
        Part::NeedsRetry => days("needed a retry"),
        Part::Warns => days("ended with a warning"),
    }
}

/// What happened, in a sentence: the latest reason, and on how many of the runs.
pub(in crate::console::pages) fn why(troubled: &Troubled, bars: &[DayBar<'_>], today: Date) -> String {
    let runs: i64 = troubled.days.iter().map(|day| day.runs).sum();
    let hits: i64 = troubled.days.iter().map(|day| troubled.part.hits(day)).sum();
    match troubled.part {
        Part::NearLimit => {
            let usual = median(troubled.days.iter().filter_map(|day| day.longest_seconds).collect());
            let limit = troubled.limit.unwrap_or_default();
            // The first of the days on end, up to the last, that came close.
            let near = troubled.days.iter().rev().filter(|day| day.longest_seconds.is_some());
            let since = near.take_while(|day| day.longest_seconds.is_some_and(|took| is_near(took, limit))).last();
            let since = since.map_or_default(|day| sentence_middle(&day_name(day.for_date, today)));
            format!("Usually {}. Over three quarters of its limit since {since}.", about(usual))
        }
        Part::Recovers => {
            let reason =
                bars.iter().rev().find_map(|day| why_ended(RunStatus::Failed, day.failure?.reason.as_deref()?));
            format!("{} {hits} of {runs} runs failed.", reason.unwrap_or_default()).trim_start().to_owned()
        }
        Part::NeedsRetry => {
            let tried = troubled.days.iter().rev().find_map(|day| day.tried.as_deref()?.parse::<CallEnded>().ok());
            let how = match tried {
                Some(CallEnded::Timeout) => "A try timed out",
                Some(CallEnded::Crash | CallEnded::Signal) => "A try crashed",
                Some(CallEnded::Panic) => "A try panicked",
                Some(CallEnded::ExitCode) => "A try ended with an error code",
                Some(CallEnded::WorkerLost) => "A try lost its worker",
                _ => "A try failed",
            };
            format!("{how} on {hits} of {runs} runs.")
        }
        Part::Warns => format!("{hits} of {runs} runs ended with a warning."),
    }
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or_default()
}

/// The tasks that had trouble on a day or two, folded away under how many they are.
fn rest(others: &Others, alone: bool, today: Date) -> Html {
    if others.tasks.is_empty() {
        return html! {};
    }
    let tasks = if alone {
        count(others.tasks.len(), "task", "tasks")
    } else {
        count(others.tasks.len(), "other task", "other tasks")
    };
    let busiest = others.busiest.map(|(day, tasks)| {
        let day = sentence_middle(&day_name(day, today));
        if day == "today" { format!(", {tasks} of them today") } else { format!(", {tasks} of them on {day}") }
    });
    html! {
        details.fold.once {
            summary id="others" data-test="others" {
                b { (tasks) } " had trouble on one or two days and recovered" (busiest.unwrap_or_default())
            }
            p {
                @for (nth, task) in others.tasks.iter().enumerate() {
                    @if nth > 0 { ", " }
                    a href=(task_path(task)) id=(format!("other-{}", path_segment(task))) { (task) }
                }
            }
        }
    }
}
