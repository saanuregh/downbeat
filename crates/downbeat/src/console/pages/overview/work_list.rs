//! The lists of what is not at rest: what a person has to look at, which is the tasks that are not done, the most
//! urgent first, and the queues that are full; and what is paused or running. A row is a task's name with the reason
//! under it, its last 14 days, which of them are not done, and the one thing to do about it. A row of several tasks
//! is in [`together`], and what is not a task's day (a queue, a pause, a run) in [`beside`].

mod beside;
mod together;

use jiff::Timestamp;
use maud::{Html, Output, ToHtml, html};

use super::ask::Asked;
use super::words::{Words, days_said, start_path};
use super::{SHOW_ALL, may};
use crate::access::Action as AccessAction;
use crate::console::Page;
use crate::console::components::{breakable, duration, path_segment};
use crate::console::pages::charts;
use crate::console::pages::task::task_path;
use crate::operations::overview::Overview;
use crate::operations::overview::not_done::{Kind, NotDone, Row};
use crate::operations::overview::standing::TaskDays;
use crate::reasons;
use crate::rpc::types::{RunStatus, RunView};

/// How many rows of tasks that are not done are shown before "Show all".
const ROWS: usize = 12;
/// How many tasks a row of several names.
const NAMED: usize = 2;

pub(super) struct WorkList<'a> {
    pub(super) page: &'a Page,
    pub(super) overview: &'a Overview,
    pub(super) held: &'a TaskDays,
    pub(super) asked: Option<Asked>,
    pub(super) shows_all: bool,
}

/// One row, whatever it is about.
#[derive(Default)]
struct Line {
    /// The mark's tone and what it says to who cannot see it.
    mark: (&'static str, &'static str),
    name: Html,
    /// What makes it urgent, beside the name.
    due: Option<String>,
    why: Html,
    strip: Html,
    /// Which days, or for how long.
    measure: Html,
    when: Html,
    /// What `when` is, on a phone, where the table has no head.
    when_is: &'static str,
    act: Html,
    class: &'static str,
    test: &'static str,
}

impl ToHtml for Line {
    fn append_html_to(&self, output: &mut Output) {
        let (tone, says) = self.mark;
        output.push(html! {
            tr class=[(!self.class.is_empty()).then_some(self.class)] data-test=(self.test) {
                td.mark { span class=(format!("badge {tone}")) role="img" aria-label=(says) {} }
                td.what {
                    div.top { (self.name) @if let Some(due) = &self.due { span.due data-test="due" { (due) } } }
                    div.why data-test="why" { (self.why) }
                }
                td.spark { (self.strip) }
                td.for data-test="days" { (self.measure) }
                td.when data-label=(self.when_is) { (self.when) }
                td.act { (self.act) }
            }
        });
    }
}

/// "50+" for a list that was cut short.
fn count_of(shown: usize, more: bool) -> String {
    format!("{shown}{}", if more { "+" } else { "" })
}

/// The quiet line over a part of the list, which names its measures.
fn part(title: &str, count: &str, hint: &str, (measure, when): (&str, &str), strip: &str) -> Html {
    html! {
        tr.group {
            th colspan="2" scope="colgroup" {
                (title)
                span.n { (count) }
                @if !hint.is_empty() { span.hint { (hint) } }
            }
            th.spark scope="col" { (strip) }
            th scope="col" { (measure) }
            th scope="col" { (when) }
            th {}
        }
    }
}

/// Parts of a list under each other, in the same columns.
fn table(parts: &Html) -> Html {
    html! {
        table.work data-test="work" {
            colgroup { col.c-mark; col; col.c-spark; col.c-for; col.c-when; col.c-act; }
            (parts)
        }
    }
}

/// The head of the column of charts, over the first part that has any.
const DAYS_HEAD: &str = "Last 14 days";

impl WorkList<'_> {
    /// What a person has to look at: the tasks that are not done, and the queues that are full.
    pub(super) fn to_do(&self) -> Html {
        let Overview { rows, waiting, .. } = self.overview;
        if rows.is_empty() && waiting.is_empty() {
            return html! {};
        }
        let open = self.asked.as_ref().map(|asked| asked.row);
        let shown = if self.shows_all || open.is_some_and(|row| row >= ROWS) { rows.len() } else { ROWS };
        table(&html! {
            @if !rows.is_empty() {
                tbody id="not-done" data-test="not-done" {
                    (part("Not done", &self.overview.not_done().to_string(), &self.hint(), ("Which days", "Last tried"), DAYS_HEAD))
                    @for (nth, row) in rows.iter().enumerate().take(shown) {
                        @let asked = self.asked.as_ref().filter(|asked| asked.row == nth);
                        (self.row(row, asked.is_some()))
                        @if let Some(asked) = asked { tr.ask data-test="ask" { td colspan="6" { (asked.body) } } }
                    }
                    @if rows.len() > shown {
                        tr.rest { td colspan="6" { a href=(SHOW_ALL) id="show-all" data-test="show-all" { (rows.len() - shown) " more" } } }
                    }
                }
            }
            @if !waiting.is_empty() {
                tbody data-test="waiting" {
                    (part("Waiting for a free slot", &waiting.len().to_string(), "", ("Waiting for", "Since"), ""))
                    @for queue in waiting { (self.queue(queue)) }
                }
            }
        })
    }

    /// What is paused, and what is running.
    pub(super) fn under_way(&self) -> Html {
        let Overview { pauses, running, .. } = self.overview;
        // A run listed as a task's new try is not listed twice.
        let listed = |run: &RunView| {
            let mut tries = self.overview.listed().filter_map(|task| task.under_way.as_ref());
            tries.any(|try_| try_.run_id == run.run_id)
        };
        let others: Vec<&RunView> = running.items.iter().filter(|run| !listed(run)).collect();
        if pauses.items.is_empty() && others.is_empty() {
            return html! {};
        }
        table(&html! {
            @if !pauses.items.is_empty() {
                tbody data-test="paused" {
                    (part("Paused", &count_of(pauses.items.len(), pauses.next_cursor.is_some()), "", ("Paused for", "Since"), DAYS_HEAD))
                    @for pause in &pauses.items { (self.pause(pause)) }
                }
            }
            @if !others.is_empty() {
                tbody data-test="running" {
                    @let title = if others.len() < running.items.len() { "Also running" } else { "Running now" };
                    @let days_head = if pauses.items.is_empty() { DAYS_HEAD } else { "" };
                    (part(title, &count_of(others.len(), running.next_cursor.is_some()), "", ("Running for", "Started"), days_head))
                    @for run in &others { (self.running(run)) }
                    @if running.next_cursor.is_some() {
                        tr.rest { td colspan="6" { a href="/runs?status=running" id="all-running" { "All running runs" } } }
                    }
                }
            }
        })
    }

    fn now(&self) -> Timestamp {
        self.overview.now
    }

    fn words(&self) -> Words<'_> {
        Words { page: self.page, now: self.overview.now }
    }

    /// "most urgent first, 1 put right, 1 cancelled by a person".
    fn hint(&self) -> String {
        let of = |kind: Kind| self.overview.listed().filter(|task| task.kind == kind).count();
        let parts = [(of(Kind::PutRight), "put right"), (of(Kind::Cancelled), "cancelled by a person")];
        let parts = parts.into_iter().filter(|(tasks, _)| *tasks > 0).map(|(tasks, word)| format!(", {tasks} {word}"));
        ["most urgent first".to_owned()].into_iter().chain(parts).collect()
    }

    fn row(&self, row: &Row, is_open: bool) -> Line {
        let mut line = match row {
            Row::One(task) => self.task(task, is_open),
            Row::Together(tasks) => self.together(tasks, is_open),
        };
        if is_open {
            line.class = "open";
        }
        line
    }

    fn task(&self, task: &NotDone, is_open: bool) -> Line {
        let is_running = task.under_way.as_ref().is_some_and(|run| run.status == RunStatus::Running);
        let mark = match (&task.under_way, task.kind) {
            (Some(_), _) if is_running => ("run", "running"),
            (Some(_), _) => ("wait", "queued"),
            (_, Kind::Failed) => ("bad", "failed"),
            (_, Kind::Expired) => ("bad", "expired"),
            (_, Kind::DidNotStart) => ("bad", "did not start"),
            (_, Kind::CannotStart) => ("bad", "cannot start"),
            (_, Kind::Overdue) => ("bad", "overdue"),
            (_, Kind::Skipped) => ("skip", "skipped"),
            (_, Kind::Cancelled) => ("neutral", "cancelled"),
            (_, Kind::PutRight) => ("ok", "put right"),
        };
        let (when, when_is) = self.last_tried(task);
        Line {
            mark,
            name: html! {
                a href=(task_path(task.task)) id=(format!("work-{}", path_segment(task.task))) data-test="task" { (breakable(task.task)) }
            },
            due: self.words().deadline(task),
            why: self.words().why(task),
            strip: self.strip(task.task),
            measure: self.which_days(task),
            when,
            when_is,
            act: self.act(task, is_open),
            class: match task.kind {
                Kind::Cancelled => "quiet",
                Kind::PutRight => "settled",
                _ => "",
            },
            test: "not-done-task",
        }
    }

    fn strip(&self, task: &str) -> Html {
        let Some(found) = self.page.ops().registry().task(task) else { return html! {} };
        charts::strip(task, &self.overview.days_of(found, self.held), self.overview.today)
    }

    /// Which days are not done.
    fn which_days(&self, task: &NotDone) -> Html {
        let clock = self.page.clock();
        if task.kind == Kind::Overdue {
            return html! {
                @match task.last_success {
                    Some(at) => { b { (duration((self.now() - at).as_secs())) } "since a success" }
                    None => { b { "Never" } "succeeded" }
                }
            };
        }
        if let (Some((since, _)), true) = (&task.blocked, task.days.is_empty()) {
            return html! { b { "Since " (clock.short(*since, self.now())) } };
        }
        if task.days.is_empty() {
            return html! {};
        }
        html! { b { (days_said(&task.days, task.one_run_settles, self.overview.today)) } }
    }

    /// When the task was last tried, and what that is: when it failed, was due, or succeeded.
    fn last_tried(&self, task: &NotDone) -> (Html, &'static str) {
        let (at, is) = if let Some(run) = &task.under_way {
            (Some(run.started_at.unwrap_or(run.created_at)), "started")
        } else if let Some(last) = &task.last_try {
            (Some(last.ended_at), last.status.as_str())
        } else if let Some(missed) = &task.missed {
            (Some(missed.due_at), "due")
        } else if task.kind == Kind::Overdue {
            (task.last_success, "succeeded")
        } else {
            (None, "")
        };
        (html! { @if let Some(at) = at { (self.moment(at)) } }, is)
    }

    /// A time as short as a narrow column needs: "08:54", "Wed 17:30", "22 Dec".
    fn moment(&self, at: Timestamp) -> String {
        let clock = self.page.clock();
        let days_ago = (self.overview.today - clock.date(at)).get_days();
        if days_ago < 7 { clock.short(at, self.now()) } else { clock.date(at).strftime("%-d %b").to_string() }
    }

    /// The one thing to do about the task, or what is being done.
    fn act(&self, task: &NotDone, is_open: bool) -> Html {
        if let Some(run) = &task.under_way {
            let says = match run.started_at {
                Some(started) => format!("running {}", duration((self.now() - started).as_secs())),
                None => "queued".to_owned(),
            };
            let tone = if run.status == RunStatus::Running { "run" } else { "wait" };
            return html! {
                a class=(format!("badge {tone}")) href=(format!("/runs/{}", run.run_id)) id=(format!("act-{}", run.run_id)) data-test="under-way" { (says) }
            };
        }
        if let Some(done) = &task.put_right {
            return html! {
                a.badge.ok href=(format!("/runs/{}", done.run_id)) id=(format!("act-{}", done.run_id)) { "done " (self.moment(done.at)) }
            };
        }
        let id = format!("act-{}", path_segment(task.task));
        if is_open {
            return close(&id);
        }
        if let Some(last) = task.retry_of() {
            // Who may not retry it still reads there why it went wrong.
            let (says, test, label) = if may(self.page, AccessAction::Retry, task.task) {
                ("Retry…", "retry", format!("Retry {}…", task.task))
            } else {
                ("Details…", "details", format!("Details of {}…", task.task))
            };
            return html! { a.button href=(Asked::address(last.run_id)) id=(id) data-key="r" data-test=(test) aria-label=(label) { (says) } };
        }
        match task.kind {
            Kind::DidNotStart | Kind::CannotStart | Kind::Overdue if may(self.page, AccessAction::Start, task.task) => {
                let label = format!("Start {}…", task.task);
                html! { a.button href=(start_path(task)) id=(id) data-key="r" data-test="start" aria-label=(label) { "Start…" } }
            }
            _ => html! {},
        }
    }
}

/// The button that closes the open row, in the place of the one that opened it.
fn close(id: &str) -> Html {
    html! { a.button href=(super::OVERVIEW) id=(id) data-key="r" data-test="close" { "Close" } }
}

/// "a, b and 8 more".
fn named(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        _ if names.len() <= NAMED + 1 => reasons::task_names(names),
        _ => format!("{} and {} more", names[..NAMED].join(", "), names.len() - NAMED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_of_several_names_the_first_few() {
        assert_eq!(named(&["a", "b", "c"]), "a, b and c");
        assert_eq!(named(&["a", "b", "c", "d"]), "a, b and 2 more");
    }
}
