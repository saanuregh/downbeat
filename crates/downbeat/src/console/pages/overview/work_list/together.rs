//! The row of several tasks: those that failed at about the same time with the same reason, or that no server
//! started. It follows their new tries together.

use jiff::Timestamp;
use jiff::civil::Date;
use maud::html;

use super::super::ask::{Asked, retry_offered};
use super::{Line, WorkList, close, days_said, named};
use crate::console::components::path_segment;
use crate::console::pages::why_ended;
use crate::operations::overview::not_done::{Kind, NotDone};
use crate::rpc::types::RunStatus;

impl WorkList<'_> {
    /// Several tasks that failed at about the same time with the same reason, or that no server started.
    pub(super) fn together(&self, tasks: &[NotDone], is_open: bool) -> Line {
        let clock = self.page.clock();
        let did_not_start = tasks.iter().all(|task| task.failure().is_none());
        let times: Vec<Timestamp> = tasks
            .iter()
            .filter_map(|task| task.failure().map(|(at, _)| at).or_else(|| Some(task.missed.as_ref()?.due_at)))
            .collect();
        let short = |at: Option<&Timestamp>| at.map_or_default(|at| clock.short(*at, self.now()));
        let (from, to) = (short(times.iter().min()), short(times.iter().max()));
        let (between, when) = if from == to {
            (format!("at {from}"), from)
        } else {
            (format!("between {from} and {to}"), format!("{from} to {to}"))
        };
        let progress = Progress::of(tasks);
        let title = if did_not_start {
            format!("{} tasks did not start", tasks.len())
        } else {
            format!("{} tasks failed {between}", tasks.len())
        };
        let names: Vec<&str> = tasks.iter().map(|task| task.task).collect();
        let reason = if did_not_start {
            format!("No server started them {between}.")
        } else {
            tasks
                .first()
                .and_then(NotDone::failure)
                .and_then(|(_, reason)| why_ended(RunStatus::Failed, reason))
                .unwrap_or_default()
        };
        let mut days: Vec<Date> = tasks
            .iter()
            .flat_map(|task| task.days.iter().copied().chain(task.put_right.as_ref().map(|done| done.for_date)))
            .collect();
        days.sort_unstable();
        days.dedup();
        let address = Asked::address_of(tasks);
        let offered = tasks.iter().filter(|task| retry_offered(self.page, task).is_some()).count();
        let first = names.first().copied().map_or_default(path_segment);
        let (id, name_id) = (format!("act-{first}"), format!("work-group-{first}"));
        let act = if is_open {
            close(&id)
        } else if did_not_start || (progress.left > 0 && offered == 0) {
            html! { a.button href=[&address] id=(id) data-key="r" data-test="show-members" { "Show all " (tasks.len()) } }
        } else if progress.left > 0 {
            html! { a.button href=[&address] id=(id) data-key="r" data-test="retry-all" { @if progress.is_under_way() { "Retry " (offered) " more…" } @else if offered < tasks.len() { "Retry " (offered) "…" } @else { "Retry all…" } } }
        } else {
            let tone = if progress.under_way() > 0 { "run" } else { "ok" };
            html! { span class=(format!("badge {tone}")) { (progress.done) " of " (tasks.len()) " done" } }
        };
        let (mark, why) = if progress.is_under_way() {
            let tone = if progress.under_way() > 0 { ("run", "running") } else { ("ok", "put right") };
            (tone, format!("{} {reason}", progress.said()))
        } else {
            (("bad", if did_not_start { "did not start" } else { "failed" }), format!("{reason} {}.", named(&names)))
        };
        Line {
            mark,
            name: html! { a href=[address] id=(name_id) data-test="group" { (title) } },
            why: html! { (why) },
            measure: html! { b { (days_said(&days, false, self.overview.today)) } },
            when: html! { (when) },
            when_is: if did_not_start { "due" } else { "failed" },
            act,
            test: "not-done-group",
            ..Line::default()
        }
    }
}

/// How far the new tries of several tasks are.
struct Progress {
    done: usize,
    running: usize,
    queued: usize,
    left: usize,
}

impl Progress {
    fn of(tasks: &[NotDone]) -> Progress {
        let mut progress = Progress { done: 0, running: 0, queued: 0, left: 0 };
        for task in tasks {
            *(match (&task.under_way, task.kind) {
                (_, Kind::PutRight) => &mut progress.done,
                (Some(run), _) if run.status == RunStatus::Running => &mut progress.running,
                (Some(_), _) => &mut progress.queued,
                _ => &mut progress.left,
            }) += 1;
        }
        progress
    }

    fn under_way(&self) -> usize {
        self.running + self.queued
    }

    /// Whether anyone has begun to put them right.
    fn is_under_way(&self) -> bool {
        self.done + self.under_way() > 0
    }

    /// "5 are done, 3 are running, 1 waits, 1 is left."
    fn said(&self) -> String {
        let is = |count: usize| if count == 1 { "is" } else { "are" };
        let parts = [
            (self.done, format!("{} {} done", self.done, is(self.done))),
            (self.running, format!("{} {} running", self.running, is(self.running))),
            (self.queued, format!("{} {} queued", self.queued, is(self.queued))),
            (self.left, format!("{} {} left", self.left, is(self.left))),
        ];
        let parts: Vec<String> = parts.into_iter().filter(|(count, _)| *count > 0).map(|(_, part)| part).collect();
        format!("{}.", parts.join(", "))
    }
}
