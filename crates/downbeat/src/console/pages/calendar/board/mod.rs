//! The board: a day's schedules under their pipelines, in the order the definition writes them. A row
//! has the schedule's times, what they became, and the tasks that start after it, which open under
//! it with what each became in the chain of the schedule's latest run. Schedules a rule turns off
//! are folded to one line a pipeline; one a person turned off keeps its row, with who did and why.
//!
//! The ticks and buttons belong to one form ([`turn_off_form`]) by its id, as a form cannot hold
//! another. Folding and opening are `<details>`, which need no script.

mod rows;

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::Date;
use maud::{Html, html};
use uuid::Uuid;

use rows::group;

use super::{DATE_FIELD, SCHEDULE_FIELD, SHOW_FIELD, Show, View, retry};
use crate::access::Action as AccessAction;
use crate::console::Page;
use crate::console::components::{CURSOR, Clock, badge, csrf_field, pager, with_query};
use crate::console::filters::{Field, FilterBar};
use crate::console::forms::action::NOTE_FIELD;
use crate::console::pages::{count, kind_filter};
use crate::operations::{Error, Operations, Permit, calendar, chains, runs};
use crate::registry::{FollowOn, RegisteredTask, Registry, TaskKind};
use crate::rpc::types::{OverrideView, PageRequest, RunStatus, RunSummary, ScheduleDay, ScheduleDayState};
use crate::schedule::Times;
use crate::store::chains::RunBeside;
use crate::zone::IanaZone;

/// The most schedules on one page of the board, and overrides read for them: the most a list answers.
const MOST: u32 = 200;
/// What a pipeline's line counts beside what failed and what is to come.
const COUNTED: [RunStatus; 4] = [RunStatus::Running, RunStatus::Queued, RunStatus::Expired, RunStatus::Cancelled];
/// The id of the form the ticks and buttons belong to.
const FORM: &str = "turn-off";

/// A day of the calendar as the board shows it.
pub(super) struct Board<'a> {
    pub(super) date: Date,
    /// None when the day could not be read.
    pipelines: Option<Vec<(&'a str, Vec<Line<'a>>)>>,
    cursor: Option<String>,
    next_cursor: Option<String>,
    read_at: Timestamp,
}

/// What was ticked before the board was shown again, and the note given with it.
#[derive(Default)]
pub(super) struct Ticked<'a> {
    pub(super) schedules: Vec<&'a str>,
    pub(super) note: Option<&'a str>,
}

/// One schedule's row.
struct Line<'a> {
    schedule: &'a str,
    /// Whether it is written as `every(…)` or as `daily_at(…)`.
    kind: TaskKind,
    /// The names of the rules that say on which dates it runs: its own and its task's.
    rules: Vec<&'a str>,
    day: ScheduleDay,
    /// Set when a person turned the date off for it.
    turned_off: Option<OverrideView>,
    follow_ons: Vec<(FollowOn<'a>, Option<RunBeside>)>,
}

impl<'a> Board<'a> {
    pub(super) async fn read(ops: &'a Operations, date: Date, cursor: Option<String>) -> Result<Board<'a>, Error> {
        let registry = ops.registry();
        let listed = PageRequest { limit: Some(MOST), cursor: cursor.clone() };
        let (found, turned_off) = calendar::schedules_with_overrides(ops, Some(date), &listed).await?;
        let leads_on = |task: &str| registry.children.get(task).is_some_and(|children| !children.is_empty());
        let leading: Vec<Uuid> =
            found.items.iter().filter(|day| leads_on(&day.task)).filter_map(|day| Some(latest(day)?.run_id)).collect();
        let runs = chains::runs_beside(ops, &leading).await?;
        let mut turned_off: HashMap<String, OverrideView> =
            turned_off.into_iter().map(|item| (item.schedule.clone(), item)).collect();
        let mut beside: HashMap<Uuid, HashMap<String, RunBeside>> = HashMap::new();
        for run in runs {
            beside.entry(run.beside).or_default().insert(run.task_name.clone(), run);
        }
        let mut days: HashMap<String, ScheduleDay> =
            found.items.into_iter().map(|day| (day.schedule.clone(), day)).collect();
        let mut pipelines = Vec::new();
        for (pipeline, tasks) in registry.pipelines_as_written() {
            let mut lines = Vec::new();
            for task in tasks.iter().filter_map(|task| registry.task(task)) {
                for schedule in &task.schedules {
                    let Some(day) = days.remove(schedule) else { continue };
                    let mut runs = latest(&day).and_then(|run| beside.get(&run.run_id).cloned()).unwrap_or_default();
                    let follow_ons = registry
                        .follow_ons(task.spec.name)
                        .into_iter()
                        .map(|follow_on| {
                            let run = runs.remove(follow_on.task);
                            (follow_on, run)
                        })
                        .collect();
                    let turned_off = turned_off.remove(schedule);
                    let (kind, rules) = written(registry, task, schedule);
                    lines.push(Line { schedule, kind, rules, day, turned_off, follow_ons });
                }
            }
            if !lines.is_empty() {
                pipelines.push((pipeline, lines));
            }
        }
        let pipelines = Some(pipelines);
        Ok(Board { date, pipelines, cursor, next_cursor: found.next_cursor, read_at: Timestamp::now() })
    }

    /// The board of a day that could not be read: nothing but what was ticked.
    pub(super) fn unread(date: Date) -> Board<'a> {
        Board { date, pipelines: None, cursor: None, next_cursor: None, read_at: Timestamp::now() }
    }

    pub(super) fn show(&self, page: &Page, view: &View, ticked: &Ticked<'_>) -> Html {
        let find = view.find.to_lowercase();
        let asked = |line: &Line<'_>| line.is_shown(view.show) && view.kind.is_none_or(|kind| kind == line.kind);
        let groups: Vec<(&str, Vec<&Line<'_>>)> = self
            .pipelines
            .iter()
            .flatten()
            .map(|(pipeline, lines)| {
                let found = lines.iter().filter(|line| line.matches(pipeline, &find));
                (*pipeline, found.filter(|line| asked(line) || line.is_row_of(view)).collect())
            })
            .filter(|(_, lines): &(_, Vec<_>)| !lines.is_empty())
            .collect();
        let permit = page.session().permit();
        let registry = page.ops().registry();
        let day = Day {
            date: self.date,
            today: page.clock().date(self.read_at),
            now: self.read_at,
            clock: page.clock(),
            address: &view.address(Some(self.date)),
            zone: page.zone(),
            permit,
            registry,
            picks: false,
        };
        let all_lines = || groups.iter().flat_map(|(_, lines)| lines);
        let can_pick = permit.may_everywhere(AccessAction::AddOverride)
            || all_lines().any(|line| day.can_turn_off(line))
            || (!ticked.schedules.is_empty() && permit.has_any(AccessAction::AddOverride));
        // What was ticked stays so, on coming back from what another button asked.
        let day = Day { picks: can_pick && (view.picks || !ticked.schedules.is_empty()), ..day };
        let shown: Vec<&str> = all_lines().filter(|line| day.has_box(line)).map(|line| line.schedule).collect();
        let needs_form = day.picks
            || all_lines().any(|line| {
                day.can_remove_override(line)
                    || day.can_retry_main(line)
                    || line.follow_ons.iter().any(|(follow_on, run)| day.can_retry_follow_on(follow_on, run.as_ref()))
            });
        html! {
            (self.bar(view, can_pick, day.picks))
            @if needs_form {
                (turn_off_form(page, self.date, view, self.cursor.as_deref(), ticked, &shown))
            }
            @if groups.is_empty() {
                p.empty data-test="entries" {
                    @if self.pipelines.is_none() { "The schedules could not be read. Try again." }
                    @else if view.is_narrowed() && self.cursor.is_none() && self.next_cursor.is_none() { "No schedule matches." }
                    @else if view.is_narrowed() { "No schedule on this page matches." }
                    @else if self.cursor.is_some() { "No more schedules." }
                    @else { "No schedules on this date." }
                }
            } @else {
                div.board.no-ticks[!day.picks] data-test="entries" {
                    div.board-head {
                        span.tick {
                            @if day.picks {
                                input type="checkbox" hidden data-ticks aria-label="Tick every schedule shown";
                            }
                        }
                        span.name {
                            "Schedule"
                            // What was looked for stays open.
                            @if !view.is_narrowed() {
                                a href=(self.address(&View { folded: !view.folded, ..view.clone() })) data-test="fold" {
                                    @if view.folded { "Open all" } @else { "Fold all" }
                                }
                            }
                        }
                        span { "When" }
                        span data-test="read-at" { (day.result_heading()) }
                    }
                    @for (pipeline, lines) in &groups {
                        (group(pipeline, lines, day, ticked, view))
                    }
                }
            }
            (pager(&self.address(view), self.next_cursor.as_deref()))
        }
    }

    /// This page of the board seen as `view`.
    fn address(&self, view: &View) -> String {
        with_query(&view.address(Some(self.date)), CURSOR, self.cursor.as_deref())
    }

    /// How many schedules are on this page of the board, which most days is all of them, and how many of them
    /// failed, had times with no run and are off, whatever the filters show. Nothing for a day that could not be
    /// read.
    pub(super) fn tally(&self) -> Vec<Html> {
        let Some(pipelines) = &self.pipelines else { return Vec::new() };
        let lines = || pipelines.iter().flat_map(|(_, lines)| lines);
        // Said on every day, so that nothing moves from one to the next.
        let all = html! { span.muted { (count(lines().count(), "schedule", "schedules")) } };
        let some = Show::SOME.into_iter().filter_map(|show| {
            let found = lines().filter(|line| line.is_shown(show)).count();
            let (tone, words) = match show {
                Show::Failed => ("bad", "failed"),
                Show::NoRecord => ("neutral", "had times with no run"),
                Show::Off => ("skip", "off"),
                Show::All => return None,
            };
            (found > 0).then(|| badge(tone, &format!("{found} {words}")))
        });
        std::iter::once(all).chain(some).collect()
    }

    /// The filters over the board, and the way to turn schedules off: first to their boxes, then the button that
    /// turns the ticked ones off, which says how many they are (`keys.js`).
    fn bar(&self, view: &View, can_pick: bool, picks: bool) -> FilterBar {
        let cleared = View { folded: view.folded, picks, ..View::default() };
        let statuses = Show::SOME.map(|show| (show.word(), show.label()));
        let mut bar = FilterBar::new("/calendar")
            .clear(cleared.address(Some(self.date)))
            .hidden(cleared.hidden())
            .find("schedule, task, pipeline or dates rule", &view.find)
            .field(kind_filter(view.kind, &[TaskKind::Periodic, TaskKind::SetTimes]))
            .field(Field::select(SHOW_FIELD, "Status", view.show.word(), statuses));
        if picks {
            bar = bar.action(html! {
                a.button href=(self.address(&View { picks: false, ..view.clone() })) id="stop-picking" data-test="stop-picking" { "Cancel" }
                button.primary form=(FORM) { span { "Turn off" span data-ticked {} "…" } }
                // A screen reader says nothing of what changes inside a button.
                span.unseen data-ticked-said aria-live="polite" {}
            });
        } else if can_pick {
            bar = bar.action(html! {
                a.button href=(self.address(&View { picks: true, ..view.clone() })) id="pick" data-test="pick" { "Turn off…" }
            });
        }
        bar
    }
}

/// How a schedule of `task` is written, and the names of the rules for its dates.
fn written<'a>(registry: &'a Registry, task: &'a RegisteredTask, schedule: &str) -> (TaskKind, Vec<&'a str>) {
    let found = registry.schedules.get(schedule);
    let kind = match found.map(|found| &found.times) {
        Some(Times::Every { .. }) => TaskKind::Periodic,
        Some(Times::DailyAt(_)) | None => TaskKind::SetTimes,
    };
    let own = found.and_then(|found| found.on.as_ref()).map(|rule| rule.name);
    (kind, own.into_iter().chain(task.spec.dates.as_ref().map(|rule| rule.name)).collect())
}

/// The form of the ticks and buttons: the day and view to come back to, the note given before, and a box
/// for each schedule ticked before that has none on the board, `shown` being those that do.
fn turn_off_form(
    page: &Page,
    date: Date,
    view: &View,
    cursor: Option<&str>,
    ticked: &Ticked<'_>,
    shown: &[&str],
) -> Html {
    let elsewhere: Vec<&&str> = ticked.schedules.iter().filter(|schedule| !shown.contains(schedule)).collect();
    html! {
        form id=(FORM) method="post" action="/calendar/overrides" {
            (csrf_field(page.session()))
            input type="hidden" name=(DATE_FIELD) value=(date.to_string());
            (view.hidden())
            @if let Some(cursor) = cursor { input type="hidden" name=(CURSOR) value=(cursor); }
            @if let Some(note) = ticked.note { input type="hidden" name=(NOTE_FIELD) value=(note); }
            @if !elsewhere.is_empty() {
                fieldset.choices {
                    legend { "Ticked, and not shown below" }
                    @for schedule in elsewhere {
                        label.choice {
                            input type="checkbox" name=(SCHEDULE_FIELD) value=(schedule) checked;
                            (schedule)
                        }
                    }
                }
            }
        }
    }
}

/// The day a row is of, and when it is seen.
#[derive(Clone, Copy)]
struct Day<'a> {
    date: Date,
    today: Date,
    now: Timestamp,
    clock: Clock<'a>,
    /// Its board as it is seen now.
    address: &'a str,
    zone: &'a IanaZone,
    permit: &'a Permit,
    registry: &'a Registry,
    /// Whether the rows have boxes, to turn the date off for those ticked.
    picks: bool,
}

impl Day<'_> {
    fn has_box(self, line: &Line<'_>) -> bool {
        self.picks && self.can_turn_off(line)
    }

    fn can_turn_off(self, line: &Line<'_>) -> bool {
        line.can_turn_off() && self.permit.may_on_schedule(self.registry, AccessAction::AddOverride, line.schedule)
    }

    fn can_remove_override(self, line: &Line<'_>) -> bool {
        line.turned_off.is_some()
            && self.permit.may_on_schedule(self.registry, AccessAction::RemoveOverride, line.schedule)
    }

    fn can_retry_main(self, line: &Line<'_>) -> bool {
        line.turned_off.is_none()
            && latest(&line.day).is_some_and(retry::is_offered)
            && self.permit.may_on_task(self.registry, AccessAction::Retry, &line.day.task)
    }

    fn can_retry_follow_on(self, follow_on: &FollowOn<'_>, run: Option<&RunBeside>) -> bool {
        run.is_some_and(|run| runs::may_retry(run.status, run.skipped_because) && !run.expired_quietly)
            && self.permit.may_on_task(self.registry, AccessAction::Retry, follow_on.task)
    }

    /// The heading of what the rows became. The page does not refresh itself, so today's says when it
    /// was read.
    fn result_heading(self) -> String {
        match self.date.cmp(&self.today) {
            std::cmp::Ordering::Less => "Result".to_owned(),
            std::cmp::Ordering::Equal => format!("At {}", self.clock.short_on(self.now, self.date)),
            std::cmp::Ordering::Greater => String::new(),
        }
    }
}

impl Line<'_> {
    /// Whether `find`, in lower case, is in a name of its own or of a task it leads to.
    fn matches(&self, pipeline: &str, find: &str) -> bool {
        self.names_itself(pipeline, find) || self.follow_ons.iter().any(|(follow_on, _)| contains(follow_on.task, find))
    }

    /// Whether `find` is in the name of the schedule, its task, its pipeline or a rule for its dates.
    fn names_itself(&self, pipeline: &str, find: &str) -> bool {
        let names = [self.schedule, self.day.task.as_str(), pipeline];
        names.into_iter().chain(self.rules.iter().copied()).any(|name| contains(name, find))
    }

    fn is_shown(&self, show: Show) -> bool {
        match show {
            Show::All => true,
            Show::Failed => self.failed(),
            Show::NoRecord => self.turned_off.is_none() && self.without_record() > 0,
            Show::Off => !self.can_turn_off(),
        }
    }

    /// Whether it was just acted on, so that it stays in view.
    fn is_row_of(&self, view: &View) -> bool {
        view.row.as_deref() == Some(self.schedule)
    }

    /// Why a rule turns its date off, when one does and no person did.
    fn off_by_rule(&self) -> Option<&str> {
        match &self.day.day {
            ScheduleDayState::Off { reason } if self.turned_off.is_none() => Some(reason),
            _ => None,
        }
    }

    fn can_turn_off(&self) -> bool {
        self.turned_off.is_none() && self.off_by_rule().is_none()
    }

    /// How many of its occurrences became a run of `status`.
    fn count(&self, status: RunStatus) -> u32 {
        match &self.day.day {
            ScheduleDayState::Runs { outcomes, .. } => {
                outcomes.iter().filter(|outcome| outcome.status == status).map(|outcome| outcome.count).sum()
            }
            _ => 0,
        }
    }

    /// How many of its past occurrences have neither a run nor a reason on record.
    fn without_record(&self) -> u32 {
        match &self.day.day {
            ScheduleDayState::Runs { no_run, .. } => *no_run,
            _ => 0,
        }
    }

    fn upcoming(&self) -> u32 {
        match &self.day.day {
            ScheduleDayState::Runs { upcoming, .. } => *upcoming,
            _ => 0,
        }
    }

    fn follow_ons_in(&self, status: RunStatus) -> usize {
        self.follow_ons.iter().filter(|(_, run)| run.as_ref().is_some_and(|run| run.status == status)).count()
    }

    fn follow_ons_failed(&self) -> usize {
        self.follow_ons_in(RunStatus::Failed)
    }

    /// Whether its row, with the tasks that start after it folded away, says all that its pipeline's line counts of
    /// it: of those tasks it counts only the ones that failed.
    fn row_says_all(&self) -> bool {
        COUNTED.iter().all(|status| self.follow_ons_in(*status) == 0)
    }

    /// Whether a run of it, or of a task that starts after it, is in `status`.
    fn has(&self, status: RunStatus) -> bool {
        self.count(status) > 0 || self.follow_ons_in(status) > 0
    }

    /// Whether every occurrence so far has a run on record, and what started after each is known: the
    /// tasks that follow are read for the latest occurrence alone.
    fn is_accounted_for(&self) -> bool {
        match &self.day.day {
            ScheduleDayState::Runs { occurrences, latest: Some(_), no_run: 0, .. } => {
                *occurrences == 1 || self.follow_ons.is_empty()
            }
            _ => false,
        }
    }

    fn failed(&self) -> bool {
        self.has(RunStatus::Failed)
    }
}

fn contains(name: &str, find: &str) -> bool {
    name.to_lowercase().contains(find)
}

/// What a schedule's latest occurrence with an outcome became.
fn latest(day: &ScheduleDay) -> Option<&RunSummary> {
    match &day.day {
        ScheduleDayState::Runs { latest, .. } => latest.as_ref(),
        _ => None,
    }
}
