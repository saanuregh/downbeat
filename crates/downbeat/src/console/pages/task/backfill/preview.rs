//! What a backfill would do, before it starts: a question for each task that would leave dates not
//! done, then every task its dates reach, with what would become of it and why, and what else could be
//! done with it. The answers are fields of the one form ([`Answers`]); it starts the backfill only once
//! every question has one, and as they were previewed.

use maud::{Html, html};

use super::super::step;
use super::answers::{Answer, Answers, choice_field, lacks_field, previewed};
use super::explained;
use crate::access::Action as AccessAction;
use crate::backfill::choices::{Choices, can_run_first};
use crate::backfill::plan::{Plan, PlanRow};
use crate::chain_plan::{DependsOn, Verdict};
use crate::console::Page;
use crate::console::components::{data_table, whole_dates};
use crate::console::forms::Fields;
use crate::console::forms::action::{Tone, back_button, carried, confirm_button};
use crate::console::page_header::{Header, SectionHead};
use crate::pipeline::FactTest;
use crate::reasons::{self, task_names};
use crate::registry::RegisteredTask;
use crate::rpc::types::BackfillRequest;
use crate::zone::IanaZone;

pub(super) struct Preview<'a> {
    pub(super) page: &'a Page,
    /// The task whose page asked.
    pub(super) name: &'a str,
    /// The task the backfill starts with.
    pub(super) task: &'a RegisteredTask,
    pub(super) request: &'a BackfillRequest,
    pub(super) plan: &'a Plan,
    pub(super) answers: &'a Answers,
}

/// A task that would leave dates not done, or did before it was answered.
struct Question<'a> {
    row: &'a PlanRow,
    /// Its verdicts that leave dates not done, or may, each with how many; none once an answer mended them.
    blocked: Vec<(&'a Verdict, usize)>,
    lacks: Vec<String>,
    offered: Vec<Answer>,
    answer: Option<Answer>,
}

impl Question<'_> {
    /// Whether the backfill may start as far as this task goes.
    fn is_answered(&self) -> bool {
        self.answer == Some(Answer::AsIs) || !self.blocked.iter().any(|(verdict, _)| verdict.leaves_not_done())
    }
}

impl Preview<'_> {
    /// `changed` when the person confirmed answers this preview had not gone by.
    pub(super) fn render(&self, fields: &Fields, changed: bool) -> Html {
        let Preview { page, plan, .. } = *self;
        let BackfillRequest { task, from, to, continue_on_failure, .. } = self.request;
        let all = plan.dates + plan.passed_over;
        let dates = if all == 1 { "1 date".to_owned() } else { format!("{all} dates") };
        let dates = if self.request.only_missing && all > 0 {
            format!("{} of {dates}, those with something missing", plan.dates)
        } else {
            dates
        };
        let starts_with = (self.name != task).then(|| format!("starts with {task}"));
        let facts = [format!("{from} to {to}"), dates].into_iter().chain(starts_with);
        let questions = self.questions();
        let answered = questions.iter().all(Question::is_answered);
        let controls: Vec<Control> = (0..plan.rows.len()).map(|at| self.control(at, &questions)).collect();
        let chooses = controls.contains(&Control::Choose);
        let asks = !questions.is_empty() || chooses;
        let asked = |task: &str| {
            questions.iter().any(|question| question.row.task == task)
                || plan.rows.iter().zip(&controls).any(|(row, control)| row.task == task && *control == Control::Choose)
        };
        html! {
            (Header::new(format!("Backfill {}?", self.name)).facts(facts))
            form method="post" action=(page.address()) data-test="confirm-form" {
                (carried(page, fields, Answers::is_field))
                @if plan.dates == 0 {
                    (Answers::carried(fields))
                    p.empty data-test="nothing-to-run" {
                        @if plan.passed_over == 0 {
                            (task) " has no date in this range, so nothing would run."
                        } @else {
                            "Nothing is missing on these dates, so nothing would run. To run them again, go back and \
                             choose every date."
                        }
                    }
                } @else {
                    (previewed(&Choices::of(self.request)))
                    (self.answers.not_asked(asked))
                    @if changed {
                        p.message.paused data-test="changed" { "You changed what runs, so nothing has started. This is the new plan." }
                    }
                    @for question in &questions { (self.ask(question)) }
                    @if answered && let Some(not_finished) = reasons::would_not_finish(plan, *continue_on_failure) {
                        p.message.bad data-test="stops" { (whole_dates(&not_finished)) }
                    }
                    (SectionHead::new("What would run").fact("on each date, if every run succeeds"))
                    (self.table(&controls, chooses))
                }
                div.actions {
                    @if plan.dates > 0 && answered {
                        (confirm_button(Tone::Primary, "Start the backfill"))
                    }
                    @if asks {
                        button.primary[!answered] data-test="preview-again" { "Preview again" }
                    }
                    (back_button())
                }
            }
        }
    }

    fn questions(&self) -> Vec<Question<'_>> {
        let registry = self.page.ops().registry();
        let permit = self.page.session().permit();
        let mut questions: Vec<Question<'_>> = Vec::new();
        for row in &self.plan.rows {
            let blocked = row.verdicts.iter();
            let blocked = blocked.filter(|(verdict, _)| verdict.leaves_not_done() || !verdict.missing().is_empty());
            let blocked: Vec<_> = blocked.map(|(verdict, count)| (verdict, *count)).collect();
            let was_asked = self.answers.lacked(row.task).is_some();
            if (blocked.is_empty() && !was_asked) || questions.iter().any(|asked| asked.row.task == row.task) {
                continue;
            }
            let can_run_first = |other: &str| self.can_run_first(row.task, other);
            let lacks = self.answers.lacks(row.task, lacks(&blocked), can_run_first);
            let mut offered = Vec::new();
            if !lacks.is_empty() && lacks.iter().all(|other| can_run_first(other)) {
                offered.push(Answer::RunFirst);
            }
            if permit.may_on_task(registry, AccessAction::StartBackfill, row.task) {
                offered.push(Answer::IgnoreConditions);
            }
            if row.depth > 0 {
                offered.push(Answer::LeaveOut);
            }
            if self.request.continue_on_failure {
                offered.push(Answer::AsIs);
            }
            let answer = self.answers.of(row.task).filter(|answer| offered.contains(answer));
            questions.push(Question { row, blocked, lacks, offered, answer });
        }
        questions
    }

    /// Whether running `other` first would give `task` what it needs or waits for, and the caller
    /// is allowed to backfill `other`.
    fn can_run_first(&self, task: &str, other: &str) -> bool {
        let registry = self.page.ops().registry();
        let on_same_date = registry.task(task).is_some_and(|task| {
            let mut facts = task.needs.iter().chain(&task.waits);
            facts.all(|fact| fact.task != other || fact.test == FactTest::DoneOnSameDate)
        });
        on_same_date
            && can_run_first(registry, self.task, other)
            && self.page.session().permit().may_on_task(registry, AccessAction::StartBackfill, other)
    }

    fn ask(&self, question: &Question<'_>) -> Html {
        let Question { row, blocked, lacks, offered, answer } = question;
        let task = row.task;
        let open = !question.is_answered();
        let lead = format!("question-{task}");
        html! {
            div.panel.decide.failed[open] data-test="question" {
                (lacks_field(task, lacks))
                @if !blocked.is_empty() && *answer != Some(Answer::AsIs) {
                    @for (nth, (verdict, count)) in blocked.iter().enumerate() {
                        p.lead id=[(nth == 0).then_some(&lead)] {
                            (reasons::would_become(row, verdict, *count, self.plan.looked_at))
                        }
                        p {
                            @if let Some(why) = reasons::why(verdict, self.page.zone()) { (why) "." }
                            @if !verdict.missing().is_empty() && let Some(forgotten) = reasons::may_be_forgotten(self.plan) {
                                " " (whole_dates(&forgotten))
                            }
                        }
                    }
                } @else {
                    p.lead id=(lead) { (answered(task, lacks, *answer)) }
                }
                fieldset.choices aria-labelledby=(lead) {
                    @for offered in offered {
                        @let (label, hint) = self.option(question, *offered);
                        (explained(&choice_field(task), offered.value(), *answer == Some(*offered), open, &label, &hint))
                    }
                }
            }
        }
    }

    /// An answer's label and what it does.
    fn option(&self, question: &Question<'_>, answer: Answer) -> (String, String) {
        let (task, own) = (question.row.task, self.task.spec.name);
        let names = task_names(&question.lacks.iter().map(String::as_str).collect::<Vec<_>>());
        let one = question.lacks.len() == 1;
        match answer {
            Answer::RunFirst => {
                let (it_is, it_fails) = if one { ("it is", "it fails") } else { ("they are", "one fails") };
                let hint = format!("On each date {it_is} missing, before {own}. If {it_fails}, the date is not done.");
                (format!("Run {names} first"), hint)
            }
            Answer::IgnoreConditions if question.lacks.is_empty() => {
                (format!("Run {task} anyway"), "It checks none of its conditions.".to_owned())
            }
            Answer::IgnoreConditions => (
                format!("Run {task} without {}", if one { "it" } else { "them" }),
                "It checks none of its conditions. For when what it needs is there but the record of it is gone, or \
                 these dates can do without it."
                    .to_owned(),
            ),
            Answer::LeaveOut => {
                let after = self.page.ops().registry().follow_ons(task);
                let after: Vec<&str> = after.iter().map(|after| after.task).collect();
                let hint = if after.is_empty() {
                    "Nothing else follows it.".to_owned()
                } else {
                    format!("With what follows it: {}.", task_names(&after))
                };
                (format!("Leave {task} out"), hint)
            }
            Answer::AsIs => {
                ("Go on without those dates".to_owned(), "They are not done, and the backfill ends failed.".to_owned())
            }
        }
    }

    /// `chooses` when a row has something to choose.
    fn table(&self, controls: &[Control], chooses: bool) -> Html {
        let plan = self.plan;
        let dates = match (plan.looked_at, plan.dates) {
            (1, 1) => "On the one date".to_owned(),
            (looked_at, dates) if looked_at < dates => format!("On the first {looked_at} dates"),
            (_, dates) => format!("On the {dates} dates"),
        };
        let content = html! {
            thead { tr { th { "Task" } th.on { (dates) } th { "Why" } @if chooses { th.do { "Do" } } } }
            tbody {
                @for (row, control) in plan.rows.iter().zip(controls) {
                    @for (nth, (verdict, count)) in row.verdicts.iter().enumerate() {
                        tr.continued[nth > 0] data-test="plan-row" {
                            td.name { @if nth == 0 { (step(row.task, row.depth)) } }
                            td.nowrap { (verdict_badge(verdict, *count)) }
                            td.text.muted { (table_why(row, verdict, self.page.zone())) }
                            @if chooses {
                                td.do {
                                    @match control {
                                        Control::Choose if nth == 0 => (self.select(row)),
                                        Control::Above if nth == 0 => span.muted { "As above" },
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };
        data_table("plan", plan.rows.len(), "", content)
    }

    fn control(&self, at: usize, questions: &[Question<'_>]) -> Control {
        let row = &self.plan.rows[at];
        let reached = row.verdicts.iter().any(|(verdict, _)| !matches!(verdict, Verdict::NotReached(_)));
        let asked = questions.iter().any(|question| question.row.task == row.task);
        if row.depth == 0 || !reached || asked {
            return Control::Nothing;
        }
        let earlier = (0..at).filter(|&earlier| self.plan.rows[earlier].task == row.task);
        let shown = earlier.map(|earlier| self.control(earlier, questions)).any(|control| control == Control::Choose);
        if shown { Control::Above } else { Control::Choose }
    }

    fn select(&self, row: &PlanRow) -> Html {
        let answer = self.answers.of(row.task);
        let by_itself = if row.has_conditions { "By its rules" } else { "Run" };
        let can_ignore = row.has_conditions
            && self.page.session().permit().may_on_task(
                self.page.ops().registry(),
                AccessAction::StartBackfill,
                row.task,
            );
        html! {
            select name=(choice_field(row.task)) aria-label=(format!("What to do with {}", row.task)) data-test="do" {
                option value="" { (by_itself) }
                @if can_ignore {
                    option value=(Answer::IgnoreConditions.value()) selected[answer == Some(Answer::IgnoreConditions)] {
                        "Run anyway"
                    }
                }
                option value=(Answer::LeaveOut.value()) selected[answer == Some(Answer::LeaveOut)] { "Leave out" }
            }
        }
    }
}

/// What a row of the table offers to do with its task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    Choose,
    /// An earlier row of the same task has the choice.
    Above,
    Nothing,
}

/// The tasks these verdicts say are missing, each once.
fn lacks(blocked: &[(&Verdict, usize)]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (verdict, _) in blocked {
        for missing in verdict.missing() {
            let task = missing.task();
            if !names.iter().any(|name| name == task) {
                names.push(task.to_owned());
            }
        }
    }
    names
}

/// A question's heading once it has an answer.
fn answered(task: &str, lacks: &[String], answer: Option<Answer>) -> String {
    let names = task_names(&lacks.iter().map(String::as_str).collect::<Vec<_>>());
    match answer {
        Some(Answer::RunFirst) if lacks.len() == 1 => format!("{names} runs first, for {task}"),
        Some(Answer::RunFirst) => format!("{names} run first, for {task}"),
        Some(Answer::IgnoreConditions) if lacks.is_empty() => format!("{task} runs anyway"),
        Some(Answer::IgnoreConditions) => format!("{task} runs without {names}"),
        Some(Answer::LeaveOut) => format!("{task} is left out"),
        Some(Answer::AsIs) => format!("The dates {task} is blocked on are left not done"),
        None => format!("{task} is no longer blocked"),
    }
}

/// Why, for the table: a blocked task's question says the rest.
fn table_why(row: &PlanRow, verdict: &Verdict, zone: &IanaZone) -> Html {
    html! {
        @match verdict {
            Verdict::Blocked(missing) | Verdict::MayBeBlocked(_, missing) => (reasons::lacks(missing)),
            Verdict::Runs if row.ignores_conditions => "Checks none of its conditions",
            Verdict::Runs if row.runs_first => "First on each date it is missing",
            _ => @if let Some(why) = reasons::why(verdict, zone) { (whole_dates(&why)) },
        }
    }
}

/// A verdict with how many dates it is for, such as "28 blocked".
fn verdict_badge(verdict: &Verdict, count: usize) -> Html {
    let (tone, word) = match verdict {
        Verdict::Runs => ("ok", "run"),
        Verdict::May(DependsOn::Paused { surely: true, .. }) => ("wait", "held"),
        Verdict::May(DependsOn::Paused { .. }) => ("wait", "may be held"),
        Verdict::May(_) => ("wait", "may run"),
        Verdict::Skipped(_) => ("skip", "skipped"),
        Verdict::Expires(_) => ("bad", "expired"),
        Verdict::Blocked(_) => ("bad", "blocked"),
        Verdict::MayBeBlocked(..) => ("wait", "may be blocked"),
        Verdict::Waits(..) => ("wait", "wait"),
        Verdict::Fails(_) => ("bad", "fail"),
        Verdict::NotReached(_) => ("skip", "not reached"),
        Verdict::LeftOut => ("neutral", "left out"),
    };
    html! { span class=(format!("badge {tone}")) data-test="verdict" { (count) " " (word) } }
}
