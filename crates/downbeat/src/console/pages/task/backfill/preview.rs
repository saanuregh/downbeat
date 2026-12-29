//! What a backfill would do, before it starts: a notice for each task that would leave dates not done,
//! then every task its dates reach, with what would become of it and why.

use maud::{Html, html};

use super::super::task_path;
use crate::backfill::plan::{Plan, PlanRow, Verdict};
use crate::console::Page;
use crate::console::components::{breakable, data_table, heading, whole_dates};
use crate::console::forms::Fields;
use crate::console::forms::action::{Tone, back_button, carried, confirm_button};
use crate::reasons;
use crate::rpc::types::BackfillRequest;

pub(super) fn plan_page(page: &Page, request: &BackfillRequest, plan: &Plan, fields: &Fields) -> Html {
    let BackfillRequest { task, from, to, continue_on_failure, .. } = request;
    let dates = if plan.dates == 1 { "1 date".to_owned() } else { format!("{} dates", plan.dates) };
    let not_finished = reasons::would_not_finish(plan, *continue_on_failure);
    let stopped: Vec<(&PlanRow, &Verdict, usize)> = plan
        .rows
        .iter()
        .flat_map(|row| row.verdicts.iter().map(move |(verdict, count)| (row, verdict, *count)))
        .filter(|(_, verdict, _)| verdict.leaves_not_done())
        .collect();
    html! {
        (heading(page.clock(), &format!("Backfill {task}?"), Some(&format!("{from} to {to} · {dates}"))))
        form method="post" action=(page.address()) data-test="confirm-form" {
            (carried(page, fields, &[]))
            @if plan.dates == 0 {
                p.empty data-test="nothing-to-run" { (task) " has no date in this range, so nothing would run." }
            } @else {
                @if !stopped.is_empty() {
                    div.panel.failed.plan-notice data-test="not-done" {
                        @for (row, verdict, count) in &stopped {
                            p.lead { (reasons::would_become(row.task, verdict, *count, plan.looked_at)) }
                            p {
                                @if let Some(why) = reasons::why(verdict) { (why) "." }
                                @if let Some(forgotten) = reasons::may_be_forgotten(plan) { " " (whole_dates(&forgotten)) }
                            }
                        }
                        @if let Some(not_finished) = not_finished {
                            p data-test="stops" { (whole_dates(&not_finished)) }
                        }
                    }
                }
                h2 { "What would run" span.aside { " · on each date, if every run succeeds" } }
                (plan_table(plan))
            }
            div.actions {
                @if plan.dates > 0 {
                    (confirm_button(Tone::Primary, "Start the backfill"))
                }
                (back_button())
            }
        }
    }
}

fn plan_table(plan: &Plan) -> Html {
    let dates = match (plan.looked_at, plan.dates) {
        (1, 1) => "On the one date".to_owned(),
        (looked_at, dates) if looked_at < dates => format!("On the first {looked_at} dates"),
        (_, dates) => format!("On the {dates} dates"),
    };
    data_table(
        "plan",
        plan.rows.len(),
        "",
        html! {
            thead { tr { th { "Task" } th { (dates) } th { "Why" } } }
            tbody {
                @for row in &plan.rows {
                    @for (nth, (verdict, count)) in row.verdicts.iter().enumerate() {
                        tr.continued[nth > 0] data-test="plan-row" {
                            td.name {
                                @if nth == 0 {
                                    div class=(format!("step depth-{}", row.depth.min(DEEPEST_INDENT))) {
                                        a href=(task_path(row.task)) { (breakable(row.task)) }
                                    }
                                }
                            }
                            td.nowrap { (verdict_badge(verdict, *count)) }
                            td.text.muted {
                            @match verdict {
                                // The notice above says the rest.
                                Verdict::Blocked(missing) => (reasons::lacks(missing)),
                                _ => @if let Some(why) = reasons::why(verdict) { (whole_dates(&why)) },
                            }
                        }
                        }
                    }
                }
            }
        },
    )
}

/// The deepest a task is indented under the ones it follows; the stylesheet has a step for each.
const DEEPEST_INDENT: usize = 5;

/// A verdict with how many dates it is for, such as "28 blocked".
fn verdict_badge(verdict: &Verdict, count: usize) -> Html {
    let (tone, word) = match verdict {
        Verdict::Runs => ("ok", "run"),
        Verdict::May(_) => ("wait", "may run"),
        Verdict::Skipped(_) => ("skip", "skipped"),
        Verdict::Expires(_) => ("bad", "expired"),
        Verdict::Blocked(_) => ("bad", "blocked"),
        Verdict::NotReached(_) => ("skip", "not reached"),
    };
    html! { span class=(format!("badge {tone}")) data-test="verdict" { (count) " " (word) } }
}
