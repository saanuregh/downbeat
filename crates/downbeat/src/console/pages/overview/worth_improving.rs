//! The tasks that got their work done with trouble, each with its last 14 days under a ceiling: its time limit,
//! or all of a day's runs. It says what happened, and not what to change. While something is not done it is folded
//! to a line.

use std::collections::HashSet;

use jiff::civil::Date;
use maud::{Html, html};

use super::SHOW_ALL;
use super::words::sentence_middle;
use crate::console::Page;
use crate::console::components::{about, breakable, day_name, path_segment, sentence};
use crate::console::pages::charts::{self, Ceiling};
use crate::console::pages::task::task_path;
use crate::console::pages::{count, why_ended};
use crate::operations::overview::standing::{DayBar, TaskDays};
use crate::operations::overview::worth_improving::{Others, Part, Troubled, is_near, worth_improving};
use crate::operations::overview::{DAYS, Overview};
use crate::rpc::types::{CallEnded, RunStatus};
use crate::units::format_duration;

/// How many tasks are shown before "more": the worst of them.
const ROWS: usize = 8;

pub(super) fn section(page: &Page, overview: &Overview, held: &TaskDays, shows_all: bool) -> Html {
    let registry = page.ops().registry();
    let not_done: HashSet<&str> = overview.listed().filter(|task| task.kind.counts()).map(|task| task.task).collect();
    let (found, others) = worth_improving(registry, &held.days, &not_done);
    let Some(worst) = found.first() else { return only_others(&others, overview.today) };
    let shown = if shows_all { found.len() } else { ROWS };
    html! {
        details.fold.once.worth open[not_done.is_empty() || shows_all] {
            summary id="worth" data-test="worth" {
                b { (count(found.len(), "task is worth improving", "tasks are worth improving")) }
                // Once it is open the rows say this.
                span.short {
                    ": " @if found.len() > 1 { "the worst, " (worst.task) ", " } @else { (worst.task) " " }
                    (said(worst)) "."
                    @if !others.tasks.is_empty() {
                        " " (count(others.tasks.len(), "other", "others")) " had trouble on a day or two."
                    }
                }
            }
            table.improve data-test="improve" {
                colgroup { col; col.c-chart; }
                thead { tr { th { "Task, worst first" } th { (charts::days_axis(overview.today, DAYS)) } } }
                tbody {
                    @for troubled in found.iter().take(shown) {
                        @if let Some(task) = registry.task(troubled.task) {
                            (row(troubled, &overview.days_of(task, held), overview.today))
                        }
                    }
                    @if found.len() > shown {
                        tr.rest { td colspan="2" { a href=(SHOW_ALL) id="all-worth-improving" { (found.len() - shown) " more" } } }
                    }
                }
            }
            @if !others.tasks.is_empty() {
                p data-test="others" {
                    b { (count(others.tasks.len(), "other", "others")) } (had_some(&others, overview.today)) ": " (names(&others))
                }
            }
        }
    }
}

/// What the trouble of a task is, in a few words.
pub(in crate::console::pages) fn trouble(part: Part) -> &'static str {
    match part {
        Part::NearLimit => "close to its time limit",
        Part::Recovers => "fails, then recovers",
        Part::NeedsRetry => "works only after a retry",
        Part::Warns => "finishes with warnings",
    }
}

fn row(troubled: &Troubled, days: &[DayBar<'_>], today: Date) -> Html {
    let ceiling = match troubled.limit {
        Some(limit) => Ceiling::Limit(limit),
        None => Ceiling::Runs(troubled.part, troubled.days.iter().map(|day| day.runs).max().unwrap_or(1)),
    };
    html! {
        tr data-test="improve-row" {
            td.what {
                div.top { a href=(task_path(troubled.task)) id=(format!("improve-{}", path_segment(troubled.task))) data-test="task" { (breakable(troubled.task)) } }
                div.why data-test="why" { (said_and_why(troubled, days, today)) }
            }
            td.chart { (charts::days(troubled.task, days, ceiling, today)) }
        }
    }
}

/// How much trouble a task has, after its name: "needed a retry on 9 of 14 days".
fn said(troubled: &Troubled) -> String {
    let days = |words: &str| format!("{words} on {} of {} days", troubled.hit_days, troubled.days.len());
    match troubled.part {
        Part::NearLimit => {
            let last = troubled.days.iter().rev().find_map(|day| day.longest_seconds).unwrap_or_default();
            format!("last took {} of its {} limit", about(last), troubled.limit.map_or_default(format_duration))
        }
        Part::Recovers => days("had failed runs"),
        Part::NeedsRetry => days("needed a retry"),
        Part::Warns => days("ended with a warning"),
    }
}

/// How much trouble a task has, and what happened: "Needed a retry on 9 of 14 days. A try failed on 9 of 20 runs."
pub(in crate::console::pages) fn said_and_why(troubled: &Troubled, bars: &[DayBar<'_>], today: Date) -> String {
    format!("{}. {}", sentence(&said(troubled)), why(troubled, bars, today))
}

/// What happened, in a sentence: the latest reason, and on how many of the runs.
fn why(troubled: &Troubled, bars: &[DayBar<'_>], today: Date) -> String {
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

/// " had trouble on a day or two and recovered, 2 of them today", after how many tasks.
fn had_some(others: &Others, today: Date) -> String {
    let busiest = others.busiest.map_or_default(|(day, tasks)| {
        let day = sentence_middle(&day_name(day, today));
        if day == "today" { format!(", {tasks} of them today") } else { format!(", {tasks} of them on {day}") }
    });
    format!(" had trouble on a day or two and recovered{busiest}")
}

fn names(others: &Others) -> Html {
    html! {
        @for (nth, task) in others.tasks.iter().enumerate() {
            @if nth > 0 { ", " }
            a href=(task_path(task)) id=(format!("other-{}", path_segment(task))) { (task) }
        }
    }
}

/// When no task has trouble often enough to list, those that had some are folded under how many they are.
fn only_others(others: &Others, today: Date) -> Html {
    if others.tasks.is_empty() {
        return html! {};
    }
    html! {
        details.fold.once {
            summary id="others" data-test="others" { b { (count(others.tasks.len(), "task", "tasks")) } (had_some(others, today)) }
            p { (names(others)) }
        }
    }
}
