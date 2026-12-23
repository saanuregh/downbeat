//! The board: a day's schedules under their pipelines, in the order the definition writes them. A row
//! has the schedule's times, what they became, and the tasks that start after it, which open under
//! it with what each became in the chain of the schedule's latest run. Schedules a rule turns off
//! are folded to one line a pipeline; one a person turned off keeps its row, with who did and why.
//!
//! The ticks and buttons belong to one form ([`turn_off_form`]) by its id, as a form cannot hold
//! another. Folding and opening are `<details>`, which need no script.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::Date;
use maud::{Markup, html};
use uuid::Uuid;

use super::{DATE_FIELD, FIND_FIELD, SCHEDULE_FIELD, Show, View, run_result, why};
use crate::console::Page;
use crate::console::components::{
    CURSOR, Clock, breakable, csrf_field, duration, pager, path_segment, status_badge, with_query,
};
use crate::console::forms::action::NOTE_FIELD;
use crate::describe::link_words;
use crate::operations::{Error, Operations, calendar, chains, overrides};
use crate::registry::FollowOn;
use crate::rpc::types::{OverrideView, PageRequest, RunStatus, RunSummary, ScheduleDay, ScheduleDayState};
use crate::store::chains::RunBeside;

/// The most schedules on one page of the board, and overrides read for them: the most a list answers.
const MOST: u32 = 200;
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
    day: ScheduleDay,
    /// Set when a person turned the date off for it.
    turned_off: Option<OverrideView>,
    follow_ons: Vec<(FollowOn<'a>, Option<RunBeside>)>,
}

impl<'a> Board<'a> {
    pub(super) async fn read(ops: &'a Operations, date: Date, cursor: Option<String>) -> Result<Board<'a>, Error> {
        let registry = ops.registry();
        let listed = PageRequest { limit: Some(MOST), cursor: cursor.clone() };
        let found = calendar::schedules(ops, Some(date), &listed).await?;
        let leads_on = |task: &str| registry.children.get(task).is_some_and(|children| !children.is_empty());
        let leading: Vec<Uuid> =
            found.items.iter().filter(|day| leads_on(&day.task)).filter_map(|day| Some(latest(day)?.run_id)).collect();
        let names: Vec<&str> = found.items.iter().map(|day| day.schedule.as_str()).collect();
        let (turned_off, runs) =
            tokio::try_join!(overrides::on_date(ops, date, &names), chains::runs_beside(ops, &leading))?;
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
                    lines.push(Line { schedule, turned_off: turned_off.remove(schedule), day, follow_ons });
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

    pub(super) fn show(&self, page: &Page, view: &View, ticked: &Ticked<'_>) -> Markup {
        let find = view.find.to_lowercase();
        let found: Vec<(&str, Vec<&Line<'_>>)> = self
            .pipelines
            .iter()
            .flatten()
            .map(|(pipeline, lines)| (*pipeline, lines.iter().filter(|line| line.matches(pipeline, &find)).collect()))
            .collect();
        let count = |show| found.iter().flat_map(|(_, lines)| lines).filter(|line| line.is_shown(show)).count();
        let counts = Show::EACH.map(|show| (show, count(show)));
        let mut groups = found;
        for (_, lines) in &mut groups {
            lines.retain(|line| line.is_shown(view.show));
        }
        groups.retain(|(_, lines)| !lines.is_empty());
        let shown: Vec<&str> = groups
            .iter()
            .flat_map(|(_, lines)| lines)
            .filter(|line| line.can_turn_off())
            .map(|line| line.schedule)
            .collect();
        let day = Day {
            date: self.date,
            today: page.clock().date(self.read_at),
            now: self.read_at,
            clock: page.clock(),
            address: &view.address(Some(self.date)),
        };
        html! {
            (self.bar(view, counts))
            (turn_off_form(page, self.date, view, self.cursor.as_deref(), ticked, &shown))
            @if groups.is_empty() {
                p.empty data-test="entries" {
                    @if self.pipelines.is_none() { "The schedules could not be read. Try again." }
                    @else if view.is_narrowed() && self.cursor.is_none() && self.next_cursor.is_none() { "No schedule matches." }
                    @else if view.is_narrowed() { "No schedule on this page matches." }
                    @else if self.cursor.is_some() { "No more schedules." }
                    @else { "No schedules on this date." }
                }
            } @else {
                div.board data-test="entries" {
                    div.board-head {
                        span.tick { input type="checkbox" hidden data-ticks aria-label="Tick every schedule shown"; }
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
            (pager(&self.address(view), CURSOR, self.next_cursor.as_deref()))
        }
    }

    /// This page of the board seen as `view`.
    fn address(&self, view: &View) -> String {
        with_query(&view.address(Some(self.date)), CURSOR, self.cursor.as_deref())
    }

    /// The row above the board: what to find, which schedules to show, and the button that turns the
    /// ticked ones off.
    fn bar(&self, view: &View, counts: [(Show, usize); 3]) -> Markup {
        let date = self.date.to_string();
        html! {
            div.bar {
                form.filters method="get" action="/calendar" {
                    input type="search" name=(FIND_FIELD) value=(view.find) placeholder="Schedule, task or pipeline"
                        aria-label="Find a schedule, task or pipeline" data-test="find";
                    input type="hidden" name=(DATE_FIELD) value=(date);
                    (view.hidden(FIND_FIELD))
                    button { "Find" }
                }
                nav.states aria-label="Schedules to show" {
                    @for (show, count) in counts {
                        @let words = match show { Show::All => "All", Show::Failed => "Failed", Show::Off => "Off" };
                        a
                            href=(self.address(&View { show, ..view.clone() }))
                            aria-current=[(show == view.show).then_some("true")]
                            class=[(show == Show::Failed && count > 0).then_some("bad")]
                            data-test=(format!("show-{}", show.word()))
                        { (words) " " span.n { (count) } }
                    }
                }
                div.actions {
                    span.muted data-ticked aria-live="polite" {}
                    button form=(FORM) data-test="turn-off" { "Turn off…" }
                }
            }
        }
    }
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
) -> Markup {
    let elsewhere: Vec<&&str> = ticked.schedules.iter().filter(|schedule| !shown.contains(schedule)).collect();
    html! {
        form id=(FORM) method="post" action="/calendar/overrides" data-test="override-form" {
            (csrf_field(page.session()))
            input type="hidden" name=(DATE_FIELD) value=(date.to_string());
            (view.hidden(""))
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
}

impl Day<'_> {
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
    /// Whether `find`, in lower case, is in the names of the schedule, its pipeline, or a task it leads to.
    fn matches(&self, pipeline: &str, find: &str) -> bool {
        self.names_itself(pipeline, find) || self.follow_ons.iter().any(|(follow_on, _)| contains(follow_on.task, find))
    }

    fn names_itself(&self, pipeline: &str, find: &str) -> bool {
        [self.schedule, self.day.task.as_str(), pipeline].into_iter().any(|name| contains(name, find))
    }

    fn is_shown(&self, show: Show) -> bool {
        match show {
            Show::All => true,
            Show::Failed => self.failed(),
            Show::Off => !self.can_turn_off(),
        }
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

/// A pipeline's schedules: those that run or a person turned off as rows, then those a rule turns off,
/// folded, because on a weekend or holiday they would bury the day.
fn group(pipeline: &str, lines: &[&Line<'_>], day: Day<'_>, ticked: &Ticked<'_>, view: &View) -> Markup {
    let narrowed = view.is_narrowed();
    let find = view.find.to_lowercase();
    // What was looked for is in view: a task found among those that start after a schedule, or that failed there.
    let opens = |line: &Line<'_>| match view.show {
        Show::Failed => line.follow_ons_failed() > 0,
        Show::All | Show::Off => !line.names_itself(pipeline, &find),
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
                input.tick type="checkbox" hidden data-ticks aria-label=(format!("Tick every schedule of {pipeline}"));
                details open[narrowed || !view.folded] {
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
                        @for line in &rows { (row(line, day, ticked, opens(line))) }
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
fn columns() -> Markup {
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

fn off_table(off: &[&Line<'_>]) -> Markup {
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
fn pipeline_now(rows: &[&Line<'_>], day: Day<'_>) -> Markup {
    let failed = rows.iter().filter(|line| line.failed()).count();
    let upcoming: u32 = rows.iter().map(|line| line.upcoming()).sum();
    let mut parts = Vec::new();
    if failed > 0 {
        parts.push(status_badge(RunStatus::Failed, Some(failed)));
    }
    for status in [RunStatus::Running, RunStatus::Queued, RunStatus::Expired, RunStatus::Cancelled] {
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

/// `parts` on one line, a dot between them.
fn joined(parts: &[Markup]) -> Markup {
    html! {
        @for (index, part) in parts.iter().enumerate() {
            @if index > 0 { span.muted { " · " } }
            (part)
        }
    }
}

fn task_path(task: &str) -> String {
    format!("/tasks/{}", path_segment(task))
}

/// A schedule's row, and under it the tasks that start after it.
fn row(line: &Line<'_>, day: Day<'_>, ticked: &Ticked<'_>, open: bool) -> Markup {
    html! {
        tbody {
            tr data-test="entry" {
                td.tick {
                    @if line.can_turn_off() {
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
                                }
                            }
                        }
                    }
                }
                td.when { (times(line, day)) }
                td.now data-test="counts" { div.cell { (became(line, day)) } }
            }
            @for (follow_on, run) in &line.follow_ons {
                (follow_on_row(follow_on, run.as_ref(), day))
            }
        }
    }
}

/// When the schedule fires, linking to each occurrence when there are several.
fn times(line: &Line<'_>, day: Day<'_>) -> Markup {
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
fn became(line: &Line<'_>, day: Day<'_>) -> Markup {
    let mut parts = Vec::new();
    if let Some(run) = latest(&line.day) {
        parts.push(run_result(run, day.clock, day.date));
    }
    // A row turned off keeps the room for who did and why; its times lead to each run.
    if let ScheduleDayState::Runs { occurrences, first, outcomes, no_run, upcoming, latest, .. } = &line.day.day
        && line.turned_off.is_none()
    {
        for outcome in outcomes.iter().filter(|outcome| outcome.status != RunStatus::Succeeded) {
            let shown = u32::from(latest.as_ref().is_some_and(|run| run.status == outcome.status));
            let others = usize::try_from(outcome.count.saturating_sub(shown)).unwrap_or(usize::MAX);
            if others > 0 {
                parts.push(status_badge(outcome.status, Some(others)));
            }
        }
        if *no_run > 0 {
            parts.push(html! { span.muted { @if *occurrences > 1 { (no_run) " " } "no record" } });
        }
        if *upcoming > 0 && day.date == day.today {
            parts.push(html! {
                span.muted {
                    @if *occurrences == 1 { "in " (duration((*first - day.now).as_secs())) } @else { (upcoming) " to come" }
                }
            });
        }
        // Last, as it may be long and be cut short.
        if let Some(why) = latest.as_ref().and_then(why) {
            parts.push(html! { span.muted title=(why) { (why) } });
        }
    }
    html! {
        span.became { (joined(&parts)) }
        @if let Some(turned_off) = &line.turned_off {
            span.tag.wait { "turned off" }
            span.why.muted data-test="turned-off" title=(format!("{}, by {}", turned_off.note, turned_off.created_by)) {
                (turned_off.created_by.split('@').next().unwrap_or_default()) ": " (turned_off.note)
            }
            button form=(FORM) formaction=(format!("/calendar/overrides/{}/remove", turned_off.override_id))
                data-test="remove-override" aria-label=(format!("Turn back on {}…", line.schedule)) { "Turn back on…" }
        }
    }
}

/// A task that starts after the schedule's: on what condition, and what it became.
fn follow_on_row(follow_on: &FollowOn<'_>, run: Option<&RunBeside>, day: Day<'_>) -> Markup {
    // Deeper ones keep the last indent, so a long chain does not push the names out of the column.
    let depth = format!("cell depth-{}", follow_on.depth.min(4));
    html! {
        tr.follow-on data-test="follow-on" {
            td.tick {}
            td.name { div class=(depth) { a href=(task_path(follow_on.task)) title=(follow_on.task) { (breakable(follow_on.task)) } } }
            td.when.muted { (link_words(follow_on.parent, follow_on.link)) }
            td.now {
                @match run {
                    Some(run) => {
                        (status_badge(run.status, None))
                        " " a href=(format!("/runs/{}", run.run_id)) { (day.clock.short_on(run.at, day.date)) }
                    }
                    None => { span.muted { "not started" } }
                }
            }
        }
    }
}
