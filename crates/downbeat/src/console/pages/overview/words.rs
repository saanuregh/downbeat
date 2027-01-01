//! What is said of a task that is not done: why, since which days, and by when it must start. The overview says it in
//! a row, the task's own page under its name, and the list of tasks and the search beside it, the search with what
//! settles those days.

use jiff::Timestamp;
use jiff::civil::Date;
use maud::{Html, html};
use uuid::Uuid;

use crate::console::Page;
use crate::console::components::{day_name, duration, sentence, with_query};
use crate::console::pages::task::start::start_path_for;
use crate::console::pages::task::task_path;
use crate::console::pages::why_ended;
use crate::operations::overview::not_done::{Kind, NotDone};
use crate::rpc::types::RunStatus;
use crate::units::format_duration;

pub(in crate::console::pages) struct Words<'a> {
    pub(in crate::console::pages) page: &'a Page,
    pub(in crate::console::pages) now: Timestamp,
}

impl Words<'_> {
    /// "must start by 09:15, 23 min left".
    fn must_start_by(&self, by: Timestamp) -> String {
        let left = by.duration_since(self.now);
        let left = match left.as_mins() {
            0 => ", less than a minute left".to_owned(),
            minutes @ 1..60 => format!(", {minutes} min left"),
            minutes @ 60..1440 => format!(", {} left", duration(minutes * 60)),
            _ => String::new(),
        };
        format!("must start by {}{left}", self.page.clock().short(by, self.now))
    }

    /// Who did something: "you", or their name.
    pub(in crate::console::pages) fn who<'n>(&self, name: &'n str) -> &'n str {
        if self.page.session().email == name { "you" } else { name }
    }

    /// Whose something is: "your", or "asha@example.com's".
    fn whose(&self, name: &str) -> String {
        match self.who(name) {
            "you" => "your".to_owned(),
            name => format!("{name}'s"),
        }
    }

    /// Why the task is listed, in a sentence or two, and what follows from it.
    pub(in crate::console::pages) fn why(&self, task: &NotDone) -> Html {
        html! { (self.reason(task)) @if task.under_way.is_none() { (after(task)) } }
    }

    /// Why the task is listed, without what follows from it. [`says_why_of`] tells when that is why its run ended so.
    pub(in crate::console::pages) fn reason(&self, task: &NotDone) -> String {
        let clock = self.page.clock();
        let at = |at: Timestamp| clock.short(at, self.now);
        if let Some(run) = &task.under_way {
            let retried =
                run.actor.as_deref().map(|by| format!("Started by {} at {}.", self.who(by), at(run.created_at)));
            let says = match (run.status, &run.progress) {
                (RunStatus::Running, Some(progress)) => sentence(progress),
                (RunStatus::Running, None) => "Running again.".to_owned(),
                _ => "It waits to run again.".to_owned(),
            };
            return retried.into_iter().chain([says]).collect::<Vec<_>>().join(" ");
        }
        let last = task.last_try.as_ref();
        let reason = || last.map(|last| why_ended(last.status, &last.reason).unwrap_or_else(|| sentence(&last.reason)));
        match task.kind {
            Kind::Failed => {
                let reason = reason().unwrap_or_default();
                match self.failed_retry(task) {
                    Some(retry) => format!("{retry}: {reason}"),
                    None => reason,
                }
            }
            // These say how they ended themselves.
            Kind::Skipped | Kind::Expired | Kind::Cancelled => last.map_or_default(|last| sentence(&last.reason)),
            Kind::DidNotStart => match &task.missed {
                Some(missed) => format!("No server started it at {}.", at(missed.due_at)),
                None => "No server started it.".to_owned(),
            },
            Kind::CannotStart => {
                let error = task.blocked.as_ref().map_or_default(|(_, error)| error.trim_end_matches('.'));
                format!("Its schedule cannot start it: {error}.")
            }
            Kind::Overdue => match self.expected_every(task.task) {
                Some(every) => format!("Overdue: it should succeed every {every}."),
                None => "Overdue.".to_owned(),
            },
            Kind::PutRight => self.put_right(task),
        }
    }

    /// "Your retry failed too, at 08:54", of a failure that was one.
    fn failed_retry(&self, task: &NotDone) -> Option<String> {
        let last = task.last_try.as_ref().filter(|_| task.kind == Kind::Failed)?;
        let by = last.retried_by.as_ref()?;
        let at = self.page.clock().short(last.ended_at, self.now);
        Some(format!("{} retry failed too, at {at}", sentence(&self.whose(by))))
    }

    /// When the task must start, while it still can and no run of it is running.
    pub(in crate::console::pages) fn deadline(&self, task: &NotDone) -> Option<String> {
        let is_running = task.under_way.as_ref().is_some_and(|run| run.status == RunStatus::Running);
        task.start_by.filter(|_| !is_running).map(|by| self.must_start_by(by))
    }

    fn expected_every(&self, task: &str) -> Option<String> {
        Some(format_duration(self.page.ops().registry().task(task)?.spec.limits.expect_success_every?))
    }

    /// "Put right by your retry at 08:54, in 1m 12s."
    fn put_right(&self, task: &NotDone) -> String {
        let Some(done) = &task.put_right else { return String::new() };
        let at = self.page.clock().short(done.at, self.now);
        if done.marked {
            return format!("Marked as succeeded by {} at {at}.", self.who(&done.by));
        }
        let took =
            done.started_at.map_or_default(|started| format!(", in {}", duration((done.at - started).as_secs())));
        format!("Put right by {} run at {at}{took}.", self.whose(&done.by))
    }
}

/// Whether [`Words::reason`] says why this run ended as it did, and not what else the task is listed for.
pub(in crate::console::pages) fn says_why_of(task: &NotDone, run: Uuid) -> bool {
    let of_its_run = matches!(task.kind, Kind::Failed | Kind::Skipped | Kind::Expired | Kind::Cancelled);
    let last = task.last_try.as_ref().filter(|_| of_its_run && task.under_way.is_none());
    last.is_some_and(|last| last.run_id == run)
}

/// "3 tasks wait for it"; nothing when none does.
pub(in crate::console::pages) fn who_waits(tasks: usize) -> Option<String> {
    match tasks {
        0 => None,
        1 => Some("1 task waits for it".to_owned()),
        _ => Some(format!("{tasks} tasks wait for it")),
    }
}

/// Why a task has not run yet, around the name of the one that is not done.
pub(in crate::console::pages) const RUNS_ONLY_AFTER: [&str; 2] = ["It runs only after ", ", which is not done."];

/// The form that starts what was not started, with its schedule and day filled in.
pub(in crate::console::pages) fn start_path(task: &NotDone) -> String {
    let path = match task.days.last() {
        Some(day) => start_path_for(task.task, *day),
        None => format!("{}/start", task_path(task.task)),
    };
    with_query(&path, "schedule", task.missed.as_ref().map(|missed| missed.schedule.as_str()))
}

/// What follows from a task that is not done, after the reason.
fn after(task: &NotDone) -> Html {
    html! {
        @if let Some(who) = who_waits(task.waiting).filter(|_| task.kind.counts()) { " " (who) "." }
        @if task.works_again { " Later days are done." }
        @if task.kind == Kind::Cancelled { " Not counted." }
    }
}

/// What settles the days a task misses, when they are more than one.
pub(in crate::console::pages) fn what_settles(task: &NotDone) -> Option<&'static str> {
    match task.days.len() {
        0 | 1 => None,
        _ if task.one_run_settles => Some("one run settles it"),
        _ => Some("each needs its own run"),
    }
}

/// Some days in a few words: "Today", "Tue 29, Wed 30", "Since Mon 28" when they are all up to the newest, or
/// "5 days since Mon 21".
pub(in crate::console::pages) fn days_said(days: &[Date], one_run_settles: bool, today: Date) -> String {
    match days {
        [] => String::new(),
        [day] => day_name(*day, today),
        [first, second] if !one_run_settles => {
            format!("{}, {}", day_name(*first, today), sentence_middle(&day_name(*second, today)))
        }
        [first, ..] if one_run_settles => format!("Since {}", day_name(*first, today)),
        [first, ..] => format!("{} days since {}", days.len(), day_name(*first, today)),
    }
}

/// Days as they stand in the middle of a sentence: "today", "since Mon 28". Names of days keep their capital.
pub(in crate::console::pages) fn sentence_middle(days: &str) -> String {
    for (start, middle) in [("Today", "today"), ("Since ", "since ")] {
        if let Some(rest) = days.strip_prefix(start) {
            return format!("{middle}{rest}");
        }
    }
    days.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: i8) -> Date {
        jiff::civil::date(2030, 1, day)
    }

    #[test]
    fn days_are_said_in_a_few_words() {
        let today = day(10);
        assert_eq!(days_said(&[today], false, today), "Today");
        assert_eq!(days_said(&[day(9)], false, today), "Wed 9");
        assert_eq!(days_said(&[day(8), day(9)], false, today), "Tue 8, Wed 9");
        assert_eq!(days_said(&[day(9), day(10)], false, today), "Wed 9, today");
        assert_eq!(days_said(&[day(7), day(9), day(10)], true, today), "Since Mon 7");
        assert_eq!(days_said(&[day(7), day(9), day(10)], false, today), "3 days since Mon 7");
    }
}
