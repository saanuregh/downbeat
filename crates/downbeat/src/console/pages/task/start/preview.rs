//! What a start would do, before it is confirmed: what holds a task up and how to settle it, then every task
//! of the chain with what would become of it and why.

use axum::http::StatusCode;
use axum::response::Response;
use maud::{Html, html};

use super::super::backfill::{FROM, TO};
use super::super::{step, task_path};
use crate::access::Action as AccessAction;
use crate::chain_plan::start::StartRow;
use crate::chain_plan::{Because, DependsOn, Verdict};
use crate::console::Page;
use crate::console::components::{data_table, whole_dates};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, back_button, carried, confirm_button};
use crate::console::page_header::{Header, SectionHead};
use crate::operations::start_preview::{RunMade, StartPlan};
use crate::reasons::{self, HeldUp};

pub(super) struct Preview<'a> {
    pub(super) page: &'a Page,
    pub(super) action: &'a Action<'a>,
    /// Where Back leads; without one it shows the form again.
    pub(super) back: Option<&'a str>,
    pub(super) plan: &'a StartPlan,
    /// Whether the posted fields hold the input a backfill of the date would take.
    pub(super) has_input: bool,
}

impl Preview<'_> {
    pub(super) fn render(&self, fields: &Fields) -> Response {
        let Preview { page, action, plan, .. } = *self;
        let zone = page.zone();
        let task = plan.rows[0].task;
        let dry_run = plan.dry_run.then(|| "as a dry run".to_owned());
        let facts = [format!("for {}", plan.for_date)].into_iter().chain(dry_run).chain(action.facts.iter().cloned());
        let held_up: Vec<HeldUp> =
            plan.rows.iter().filter_map(|row| reasons::held_up(row, plan.for_date, zone)).collect();
        let offers_backfill = plan.can_backfill
            && self.has_input
            && page.session().permit().may_on_task(page.ops().registry(), AccessAction::StartBackfill, task);
        let notes: Vec<&String> = plan.notes.iter().chain(&plan.not_ready).collect();
        let body = html! {
            (Header::new(action.title).facts(facts))
            form method="post" action=(page.address()) data-test="confirm-form" {
                (carried(page, fields, |name| [FROM, TO].contains(&name)))
                @if offers_backfill {
                    input type="hidden" name=(FROM) value=(plan.for_date);
                    input type="hidden" name=(TO) value=(plan.for_date);
                }
                @if !held_up.is_empty() {
                    div.panel.decide data-test="held-up" {
                        @for HeldUp { lead, why } in &held_up {
                            p.lead.waits { (lead) }
                            p { (whole_dates(why)) }
                        }
                        @if offers_backfill {
                            p {
                                "To settle this first, backfill the one date instead. For each task held up it asks \
                                 whether to run what is missing first, where it can, run the task without it, or \
                                 leave the task out."
                            }
                        }
                    }
                }
                @if !notes.is_empty() {
                    ul.notes data-test="notes" { @for note in notes { li { (whole_dates(note)) } } }
                }
                @if !plan.false_conditions.is_empty() {
                    p.notes { "These conditions of " (task) " are false now, and it would run anyway:" }
                    ul.notes data-test="false-conditions" {
                        @for condition in &plan.false_conditions { li { (condition) } }
                    }
                }
                (SectionHead::new("What would happen").fact("if every run succeeds"))
                (self.table())
                div.actions {
                    (confirm_button(action.tone, action.confirm))
                    @if offers_backfill {
                        button formaction=(format!("{}/backfill", task_path(task))) data-test="backfill-instead" {
                            "Backfill this date instead…"
                        }
                    }
                    @match self.back {
                        Some(back) => a.button href=(back) data-test="back" { "Back" },
                        None => (back_button()),
                    }
                }
            }
        };
        page.titled(action.title).render(StatusCode::OK, body)
    }

    fn table(&self) -> Html {
        let rows = &self.plan.rows;
        let content = html! {
            thead { tr { th { "Task" } th { "Outcome" } th { "Why" } } }
            tbody {
                @for (nth, row) in rows.iter().enumerate() {
                    tr data-test="plan-row" {
                        td.name { (step(row.task, row.depth)) }
                        td.nowrap { (badge(&row.verdict)) }
                        td.text.muted { @if nth == 0 { (self.own_why(row)) } @else { (self.why(row)) } }
                    }
                }
            }
        };
        data_table("plan", rows.len(), "", content)
    }

    fn why(&self, row: &StartRow) -> Html {
        let why = reasons::start_why(row, self.plan.for_date, self.page.zone());
        html! { @if let Some(why) = why { (whole_dates(&why)) } }
    }

    /// Why, for the started task: the run it makes or joins, and what a pause, its date and its conditions do to it.
    fn own_why(&self, row: &StartRow) -> Html {
        let plan = self.plan;
        // The row's own reason says it all, in fewer words.
        let says_all = matches!(
            row.verdict,
            Verdict::Waits(None, _) | Verdict::Skipped(Because::NeedNotMet(_)) | Verdict::Fails(_)
        );
        let joins =
            |run_id| html! { "Joins run " a.mono href=(format!("/runs/{run_id}")) { (reasons::short(run_id)) } };
        html! {
            @if says_all {
                (self.why(row)) @if !matches!(plan.run, RunMade::New { .. }) { ". " }
            } @else {
                @for said in &plan.own { (whole_dates(said)) " " }
            }
            @match &plan.run {
                RunMade::New { queue } => @if !says_all && plan.own.is_empty() { "A new run on queue " (queue) },
                RunMade::JoinsBegun(run_id) => { (joins(*run_id)) ", which has begun the same work" }
                RunMade::JoinsQueued(run_id) => { (joins(*run_id)) ", already queued for the same work" }
            }
        }
    }
}

fn badge(verdict: &Verdict) -> Html {
    let (tone, word) = match verdict {
        Verdict::Runs => ("ok", "runs"),
        Verdict::May(DependsOn::Paused { surely: true, .. }) => ("wait", "held"),
        Verdict::May(DependsOn::Paused { .. }) => ("wait", "may be held"),
        Verdict::May(_) => ("wait", "may run"),
        Verdict::Waits(None, _) => ("wait", "waits"),
        Verdict::Waits(Some(_), _) => ("wait", "may wait"),
        Verdict::Skipped(Because::NeedNotMet(_)) | Verdict::Blocked(_) => ("bad", "skipped"),
        Verdict::Skipped(_) => ("skip", "skipped"),
        Verdict::MayBeBlocked(..) => ("wait", "may be skipped"),
        Verdict::Expires(_) => ("bad", "expires"),
        Verdict::Fails(_) => ("bad", "fails"),
        Verdict::NotReached(_) => ("skip", "not reached"),
        Verdict::LeftOut => ("neutral", "left out"),
    };
    html! { span class=(format!("badge {tone}")) data-test="verdict" { (word) } }
}
