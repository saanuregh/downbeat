//! What follows a run in its chain: every task after it with what became of it or why it has not run, and
//! for a run that waits, the way to what it waits for.

use std::collections::HashMap;

use maud::{Html, html};
use uuid::Uuid;

use crate::access::Action as AccessAction;
use crate::console::Page;
use crate::console::components::{data_table, status_badge, whole_dates};
use crate::console::page_header::SectionHead;
use crate::console::pages::reason_beside;
use crate::console::pages::task::start::start_path_for;
use crate::console::pages::task::step;
use crate::operations::chains::Awaited;
use crate::reasons;
use crate::rpc::types::{ChainNode, ChainView, RunView};

/// A table of the tasks after the run's; nothing when none follows it.
pub(super) fn what_follows(
    page: &Page,
    view: &RunView,
    chain: &ChainView,
    awaited: &HashMap<Uuid, Vec<Awaited>>,
) -> Html {
    let children = view.detail.as_ref().map_or(&[][..], |detail| &detail.children);
    let rows = after(chain, &view.task, children);
    if rows.is_empty() {
        return html! {};
    }
    html! {
        (SectionHead::new("What follows").fact(html! { span data-test="follows-counts" { (counts(&rows)) } }))
        (data_table("follows", rows.len(), "", html! {
            thead { tr { th { "Task" } th { "Status" } th { "Reason" } } }
            tbody {
                @for (depth, node) in &rows {
                    tr data-test="follows-row" {
                        td.name { (step(&node.task, *depth)) }
                        @match node.runs.first() {
                            Some(run) => {
                                td.nowrap {
                                    @let (href, id) =
                                        (format!("/runs/{}", run.run_id), format!("follows-{}", run.run_id));
                                    a href=(href) id=(id) data-test="follows-run" { (status_badge(run.status, None)) }
                                }
                                td.text {
                                    (whole_dates(&reason_beside(run.status, &run.reason).unwrap_or_default()))
                                    (ways_out(page, run.run_id, awaited))
                                }
                            }
                            None => {
                                td.nowrap { "–" }
                                td.text.muted { (node.reason.as_deref().unwrap_or_default()) }
                            }
                        }
                    }
                }
            }
        }))
    }
}

/// The nodes after `task`'s as an indented list shows them, each with how deep it is: a node once, under the
/// first it follows. One of `children`, the runs the run itself led to, makes a node follow it even when no
/// link of this build does.
fn after<'a>(chain: &'a ChainView, task: &str, children: &[Uuid]) -> Vec<(usize, &'a ChainNode)> {
    fn walk<'a>(
        chain: &'a ChainView,
        follows: &dyn Fn(&ChainNode) -> bool,
        depth: usize,
        found: &mut Vec<(usize, &'a ChainNode)>,
    ) {
        for node in chain.nodes.iter().filter(|node| follows(node)) {
            if found.iter().all(|(_, known)| known.task != node.task) {
                found.push((depth, node));
                walk(chain, &|next| next.parents.contains(&node.task), depth + 1, found);
            }
        }
    }
    let led_to = |node: &ChainNode| node.runs.iter().any(|run| children.contains(&run.run_id));
    let mut found = Vec::new();
    walk(chain, &|node| node.parents.iter().any(|parent| parent == task) || led_to(node), 0, &mut found);
    found
}

/// "1 queued, 2 not run", by status in the order the rows have them.
fn counts(rows: &[(usize, &ChainNode)]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for (_, node) in rows {
        let word = node.runs.first().map_or("not run", |run| run.status.as_str());
        match counts.iter_mut().find(|(known, _)| *known == word) {
            Some((_, count)) => *count += 1,
            None => counts.push((word, 1)),
        }
    }
    counts.iter().map(|(word, count)| format!("{count} {word}")).collect::<Vec<_>>().join(", ")
}

/// For a run that waits, a line for each task it still waits for: a way to start it, or its run under way.
pub(in crate::console::pages) fn ways_out(page: &Page, run_id: Uuid, awaited: &HashMap<Uuid, Vec<Awaited>>) -> Html {
    let awaited = awaited.get(&run_id).map_or(&[][..], Vec::as_slice);
    let items: Vec<Html> = awaited.iter().filter_map(|item| way_out(page, run_id, item, false)).collect();
    html! {
        @if !items.is_empty() {
            div.ways-out { @for item in items { (item) } }
        }
    }
}

/// `primary` for the run's own page, where it is the first thing to do.
pub(super) fn way_out(
    page: &Page,
    waits: Uuid,
    Awaited { task, date, under_way }: &Awaited,
    primary: bool,
) -> Option<Html> {
    let id = format!("way-out-{task}-{waits}");
    match under_way {
        Some(run_id) => Some(html! {
            span.muted data-test="under-way" {
                (task) " is under way: " a.mono href=(format!("/runs/{run_id}")) id=(id) { (reasons::short(*run_id)) }
            }
        }),
        None => page.session().permit().may_on_task(page.ops().registry(), AccessAction::Start, task).then(|| {
            html! {
                a.button.primary[primary] href=(start_path_for(task, *date)) id=(id) data-test="start-awaited" {
                    "Start " (task) "…"
                }
            }
        }),
    }
}
