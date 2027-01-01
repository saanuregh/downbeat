//! How a task stands, on its own page: under its name whether every day of it is done, in the overview's words, and
//! its last 30 days.

use std::collections::HashSet;

use jiff::civil::Date;
use maud::{Html, html};

use super::task_path;
use crate::console::Page;
use crate::console::components::{badge, day_name};
use crate::console::page_header::Header;
use crate::console::pages::charts;
use crate::console::pages::overview::ask::Asked;
use crate::console::pages::overview::words::{RUNS_ONLY_AFTER, Words, after, days_said, start_path, what_settles};
use crate::console::pages::overview::worth_improving::{much, why, words};
use crate::operations::day_state::DayState;
use crate::operations::overview::DAYS as OVERVIEW_DAYS;
use crate::operations::overview::not_done::{Kind, NotDone};
use crate::operations::overview::standing::{
    DayBar, Standing, TaskDays, done_since, last_days, standing_now, task_days, those_before,
};
use crate::operations::overview::worth_improving::{Part, worth_improving};
use crate::operations::{Error, Operations};
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::TaskView;
use crate::store::task_days::TaskDay;

/// How many days the page looks back on, today included: as long as runs are kept without a setting.
const DAYS: i64 = 30;

/// How one task stands.
pub(super) struct State<'a> {
    registry: &'a Registry,
    task: &'a RegisteredTask,
    standing: Standing,
    /// How those stand that it runs only after, when there are any.
    before: Option<Standing>,
    counted: TaskDays,
}

impl<'a> State<'a> {
    pub(super) async fn read(ops: &'a Operations, task: &'a RegisteredTask) -> Result<State<'a>, Error> {
        let (one, name) = ([task], [task.spec.name]);
        let (standing, counted) = tokio::try_join!(standing_now(ops, &one, DAYS), task_days(ops, &name, DAYS))?;
        // Apart from the task, because of all the tasks it is asked for a read looks at only so many failures.
        let before = those_before(ops.registry(), task.spec.name);
        let before = if before.is_empty() { None } else { Some(standing_now(ops, &before, DAYS).await?) };
        Ok(State { registry: ops.registry(), task, standing, before, counted })
    }

    fn listed(&self) -> Option<&NotDone> {
        let listed = self.standing.of(self.task.spec.name).filter(|_| self.task.off().is_none());
        listed.filter(|listed| listed.kind != Kind::PutRight)
    }

    /// The task's days, the oldest first.
    pub(super) fn days(&self) -> Vec<DayBar<'_>> {
        self.standing.days_of(self.task, &self.counted)
    }

    /// The first of the days that the overview looks back on.
    fn overview_from(&self) -> Date {
        let today = self.standing.recent.today;
        last_days(today, OVERVIEW_DAYS).next().unwrap_or(today)
    }

    pub(super) fn is_done(&self, days: &[DayBar<'_>]) -> bool {
        self.done_since(days).is_some()
    }

    /// Since which day every day of the task that ended is done: none while one is not, or waits for another task.
    fn done_since(&self, days: &[DayBar<'_>]) -> Option<Date> {
        if self.task.off().is_some() || self.listed().is_some() || self.waits_for().is_some() {
            return None;
        }
        done_since(days)
    }

    /// The task that is not done and that this one waits to run after, when there is no more to say of it.
    fn waits_for(&self) -> Option<&NotDone> {
        let (name, recent) = (self.task.spec.name, &self.standing.recent);
        if self.task.off().is_some() || self.standing.of(name).is_some() || recent.running_for(name).is_some() {
            return None;
        }
        self.before.as_ref()?.waits_for(self.registry, name, recent.done(name).map(|(day, _)| day).max())
    }

    /// The lines that say how the task stands. `last_run` says when it last ran, when there is no more to say of
    /// that run: then it needs no line of its own.
    pub(super) fn lines(
        &self,
        page: &Page,
        header: Header,
        days: &[DayBar<'_>],
        shown: &TaskView,
        last_run: Option<&Html>,
    ) -> Header {
        let today = self.standing.recent.today;
        let header = match self.listed() {
            // The header says that it is overdue.
            Some(listed) if listed.kind == Kind::Overdue => header,
            Some(listed) => {
                let badge = match listed.kind {
                    Kind::Cancelled => badge("neutral", "cancelled"),
                    Kind::CannotStart => badge("bad", "cannot start"),
                    _ => badge("bad", "not done"),
                };
                header.state("not-done", badge, self.not_done(page, listed, shown))
            }
            None => match self.done_since(days) {
                Some(since) if since == today => done(header, "For today.", last_run),
                Some(since) => {
                    let is_running = days.last().is_some_and(|day| day.state == DayState::UnderWay);
                    let running = if is_running { "; today's run is under way" } else { "" };
                    let says = format!("For every day since {}{running}.", day_name(since, today));
                    done(header, &says, last_run)
                }
                None => header,
            },
        };
        let header = match self.waits_for() {
            Some(before) => {
                let [start, end] = RUNS_ONLY_AFTER;
                let name = html! { a href=(task_path(before.task)) id="waits-for" { (before.task) } };
                header.state("waiting", badge("wait", "waiting"), html! { (start) (name) (end) })
            }
            None => header,
        };
        self.trouble(page, header, days)
    }

    /// "Since Mon 28; one run settles it. The exchange answered 503. 3 tasks wait for it. It must start by 09:15."
    fn not_done(&self, page: &Page, listed: &NotDone, shown: &TaskView) -> Html {
        let today = self.standing.recent.today;
        let says = Words { page, now: self.standing.now };
        // The line below it says why the last run ended so.
        let last_run = shown.last_run.as_ref().map(|last| last.run_id);
        let is_last_run = listed.last_try.as_ref().is_some_and(|last| Some(last.run_id) == last_run);
        html! {
            @if !listed.days.is_empty() {
                (days_said(&listed.days, listed.one_run_settles, today))
                @if let Some(settles) = what_settles(listed) { "; " (settles) }
                "."
            }
            @if is_last_run && listed.under_way.is_none() && listed.kind != Kind::CannotStart {
                @if let Some(retry) = says.failed_retry(listed) { " " (retry) "." }
                (after(listed))
            } @else {
                @if !listed.days.is_empty() { " " }
                (says.why(listed))
            }
            @if let Some(deadline) = says.deadline(listed) { " It " (deadline) "." }
        }
    }

    /// What the overview lists the task for under "Worth improving", over the same days.
    fn trouble(&self, page: &Page, header: Header, days: &[DayBar<'_>]) -> Header {
        let today = self.standing.recent.today;
        let first = self.overview_from();
        let lately: Vec<TaskDay> = self.counted.days.iter().filter(|day| day.for_date >= first).cloned().collect();
        // A day from before those keeps the task off that list only when its run ended on one of those.
        let is_lately = |listed: &&NotDone| {
            let ended = listed.last_try.as_ref().map(|last| page.clock().date(last.ended_at));
            listed.blocked.is_some() || listed.days.last().copied().max(ended).is_none_or(|day| day >= first)
        };
        let listed = self.listed().filter(|listed| listed.kind.counts()).filter(is_lately);
        let not_done: HashSet<&str> = listed.map(|listed| listed.task).into_iter().collect();
        let (found, _) = worth_improving(self.registry, &lately, &not_done);
        let Some(troubled) = found.first() else { return header };
        let bars: Vec<DayBar<'_>> = days.iter().filter(|day| day.date >= first).copied().collect();
        let (title, _) = words(troubled.part);
        let (much, of) = much(troubled);
        let took = if troubled.part == Part::NearLimit { "It last took " } else { "" };
        let says = format!("{took}{much} {of}. {}", why(troubled, &bars, today));
        header.state("trouble", badge("wait", &title.to_lowercase()), says)
    }

    /// Where the task's not done day is retried: in its row of the overview, or on the run's page for a day from
    /// before the overview's, which may have no such row.
    pub(super) fn retry_path(&self) -> Option<String> {
        let listed = self.listed().filter(|listed| listed.under_way.is_none())?;
        let last = listed.retry_of()?;
        let is_there = listed.days.last().is_some_and(|day| *day >= self.overview_from());
        Some(if is_there { Asked::address(last.run_id) } else { format!("/runs/{}", last.run_id) })
    }

    /// The form that starts the task: for one that no server started, with that day filled in.
    pub(super) fn start_path(&self) -> String {
        match self.listed() {
            Some(listed) if listed.kind == Kind::DidNotStart && listed.under_way.is_none() => start_path(listed),
            _ => format!("{}/start", task_path(self.task.spec.name)),
        }
    }

    pub(super) fn history(&self, days: &[DayBar<'_>], shown: &TaskView) -> Html {
        let limit = self.task.timeout(None);
        charts::history(self.task.spec.name, days, limit, shown.expected_seconds, self.standing.recent.today)
    }
}

fn done(header: Header, says: &str, last_run: Option<&Html>) -> Header {
    header.state("done", badge("ok", "done"), html! { (says) @if let Some(last_run) = last_run { " " (last_run) "." } })
}
