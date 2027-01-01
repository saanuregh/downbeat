//! What the search (`keys.js`) says of each task: beside its name how it stands, and of the one selected why, how it
//! did on the last 14 days, how long it usually takes and when it runs next. The names are on every page already, so
//! the search works before this is read, and without it.

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::Timestamp;
use maud::html;

use super::overview::words::{RUNS_ONLY_AFTER, Words, days_said, sentence_middle, what_settles, who_waits};
use super::pause::pause_says;
use super::task::task_path;
use super::tasks::{Row, TasksNow};
use super::{charts, reason_beside, when_it_starts};
use crate::console::components::{badge, day_name, duration, sentence, tone};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::day_state::DayState;
use crate::operations::overview::DAYS;
use crate::operations::overview::not_done::{Kind, NotDone};
use crate::operations::overview::standing::done_since;
use crate::rpc::types::RunStatus;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/search", get(search))
}

async fn search(ctx: PageCtx) -> PageResult {
    // Opened by its address there is no search to fill, and the list of tasks says the same.
    if !ctx.partial {
        return Ok(Page::see_other(Section::Tasks.path()));
    }
    let page = ctx.section(Section::Tasks);
    let now = TasksNow::read(&page, page.ops().registry().tasks.values().collect()).await?;
    let says = Says { page: &page, tasks: &now, words: Words { page: &page, now: now.standing.now } };
    page.ok(html! {
        div data-test="states" {
            @for task in now.rows() {
                @let Stands { tone, word, rest, why, facts } = says.stands(&task);
                div data-state-of=(task_path(task.task.spec.name)) data-test="state-of" {
                    span.palette-state { (badge(tone, word)) " " (rest) }
                    div.said { b { (why) } span { (facts.join(" · ")) } }
                    (charts::plain_strip(task.task.spec.name, &task.days))
                }
            }
        }
    })
}

/// How a task stands, as the search says it.
struct Stands {
    tone: &'static str,
    word: &'static str,
    /// Since when, or for which days.
    rest: String,
    why: String,
    facts: Vec<String>,
}

struct Says<'a> {
    page: &'a Page,
    tasks: &'a TasksNow<'a>,
    words: Words<'a>,
}

impl Says<'_> {
    /// "today 08:31", "Wed 17:30".
    fn moment(&self, at: Timestamp) -> String {
        let clock = self.page.clock();
        let said = clock.short(at, self.words.now);
        if clock.date(at) == self.tasks.standing.recent.today { format!("today {said}") } else { said }
    }

    fn stands(&self, row: &Row<'_>) -> Stands {
        if let Some(listed) = row.listed {
            return self.listed(row, listed);
        }
        let Row { task, view, days, .. } = row;
        let registry = self.page.ops().registry();
        let recent = &self.tasks.standing.recent;
        let today = recent.today;
        let last_done = recent.done(task.spec.name).map(|(_, at)| at).max();
        let done_for = recent.done(task.spec.name).map(|(day, _)| day).max();
        let none_lately = format!("No run for any of the last {DAYS} days.");
        let (tone, word, rest, why) = if let Some(off) = &view.off {
            ("neutral", "off", String::new(), sentence(off))
        } else if let Some(day) = recent.running_for(task.spec.name) {
            let day = sentence_middle(&day_name(day, today));
            ("run", "running", format!("for {day}"), format!("A run for {day} is under way."))
        } else if let Some(pause) = &view.paused {
            let since = format!("since {}", self.moment(pause.paused_at));
            ("wait", "paused", since, pause_says(pause, self.page.clock(), self.words.now))
        } else if let Some(before) = self.tasks.standing.waits_for(registry, task.spec.name, done_for) {
            ("wait", "waiting", format!("for {}", before.task), RUNS_ONLY_AFTER.join(before.task))
        } else if let Some(done) = last_done {
            let why = match done_since(days) {
                Some(since) if since == today => "Done for today.".to_owned(),
                Some(since) => format!("Done for every day since {}.", day_name(since, today)),
                None => none_lately,
            };
            ("ok", "done", self.moment(done), why)
        } else if let Some(last) = &view.last_run {
            let why = reason_beside(last.status, &last.reason);
            let why = why.unwrap_or(none_lately);
            (tone(last.status), last.status.as_str(), self.moment(last.at), why)
        } else {
            ("neutral", "never ran", String::new(), "It has not run yet.".to_owned())
        };
        Stands { tone, word, rest, why, facts: self.facts(row, last_done.filter(|_| word != "done")) }
    }

    /// "Last done today 08:31", "3 of 14 days had trouble", "usually takes 1m 2s", "every 5m, next 12:30".
    fn facts(&self, Row { task, view, days, .. }: &Row<'_>, last_done: Option<Timestamp>) -> Vec<String> {
        let troubled = days.iter().filter(|day| day.state == DayState::HadTrouble).count();
        let starts = when_it_starts(self.page.ops().registry(), task);
        let next = view.next_occurrence.map(|next| self.page.clock().short(next, self.words.now));
        let facts = [
            last_done.map(|at| format!("last done {}", self.moment(at))),
            (troubled > 0).then(|| format!("{troubled} of {} days had trouble", days.len())),
            view.expected_seconds.map(|usual| format!("usually takes {}", duration(usual))),
            view.off.is_none().then(|| next.map_or(starts.clone(), |next| format!("{starts}, next {next}"))),
        ];
        as_facts(facts)
    }

    /// A task that is not done, or that a person cancelled or just put right.
    fn listed(&self, row: &Row<'_>, task: &NotDone) -> Stands {
        let today = self.tasks.standing.recent.today;
        let days = || sentence_middle(&days_said(&task.days, task.one_run_settles, today));
        let since = |at: Timestamp| format!("since {}", self.moment(at));
        let (tone, word, rest) = match (&task.under_way, task.kind) {
            (Some(run), _) if run.status == RunStatus::Running => {
                ("run", "running", since(run.started_at.unwrap_or(run.created_at)))
            }
            (Some(run), _) => ("wait", "queued", since(run.created_at)),
            (None, Kind::Failed | Kind::Skipped | Kind::Expired | Kind::DidNotStart) => ("bad", "not done", days()),
            (None, Kind::CannotStart) => {
                ("bad", "cannot start", task.blocked.as_ref().map_or_default(|(at, _)| since(*at)))
            }
            (None, Kind::Overdue) => {
                let last = task.last_success.map(|at| format!("last done {}", self.moment(at)));
                ("bad", "overdue", last.unwrap_or_else(|| "never done".to_owned()))
            }
            (None, Kind::Cancelled) => ("neutral", "cancelled", days()),
            (None, Kind::PutRight) => {
                ("ok", "done", task.put_right.as_ref().map_or_default(|done| self.moment(done.at)))
            }
        };
        let last = task.last_try.as_ref().filter(|_| task.under_way.is_none());
        let facts = [
            last.map(|last| format!("{} {}", last.status.as_str(), self.moment(last.ended_at))),
            what_settles(task).map(str::to_owned),
            task.works_again.then(|| "later days are done".to_owned()),
            self.words.deadline(task),
            who_waits(task.waiting).filter(|_| task.kind.counts()),
            row.view.paused.is_some().then(|| "it is paused".to_owned()),
        ];
        let facts = if task.kind == Kind::PutRight { self.facts(row, None) } else { as_facts(facts) };
        Stands { tone, word, rest, why: self.words.reason(task), facts }
    }
}

/// Those there are, the first with a capital.
fn as_facts(facts: impl IntoIterator<Item = Option<String>>) -> Vec<String> {
    let mut facts: Vec<String> = facts.into_iter().flatten().collect();
    if let Some(first) = facts.first_mut() {
        *first = sentence(first);
    }
    facts
}
