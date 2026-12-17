//! Tasks that wait on each other: a circle of needs and links in which each task waits for the
//! next to succeed, so none of them can succeed first.
//!
//! A step counts only when the other task's success is the one way on: a need on a task that is
//! off is met, and so is a same-date need on a date the needed task does not have; a linked task
//! that also has a schedule, or another link without the parent, can run without it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use super::RegisteredTask;
use super::checks::components;
use crate::pipeline::NeedTest;
use crate::units::format_duration;

/// Why a task waits for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// It runs only after the other, in the other's chain.
    After,
    /// It needs the other done on the same date; `dated` when the other has a `dates` rule, so the
    /// need is met on the dates the rule leaves out.
    SameDate { dated: bool },
    /// It needs the other done within this long, which a success on any date meets.
    Within(Duration),
}

impl Wait {
    /// Whether nothing but the other task's success for the date lets the task go on.
    fn always(self) -> bool {
        matches!(self, Wait::After | Wait::SameDate { dated: false })
    }
}

/// One task waiting for another.
#[derive(Debug, Clone, Copy)]
struct Step {
    task: &'static str,
    waits_for: &'static str,
    wait: Wait,
}

impl Step {
    fn describe(self) -> String {
        let Step { task, waits_for, wait } = self;
        match wait {
            Wait::After => format!("{task} runs only after {waits_for}"),
            Wait::SameDate { .. } => format!("{task} needs {waits_for} done on the same date"),
            Wait::Within(within) => format!("{task} needs {waits_for} done within {}", format_duration(within)),
        }
    }
}

/// A circle of tasks, each waiting for the next, the last for the first; it starts with a need.
#[derive(Debug)]
pub(crate) struct WaitCycle {
    steps: Vec<Step>,
}

impl WaitCycle {
    /// The task whose need starts the circle, which `check` names.
    pub(crate) fn subject(&self) -> &'static str {
        self.steps[0].task
    }

    /// Whether none of the tasks can ever succeed, whatever the dates and whoever starts them: every
    /// step waits for a success for the same date that nothing else can stand in for, so even a run
    /// started with `ignore_conditions` helps only for its own date.
    pub(crate) fn never_met(&self) -> bool {
        self.steps.iter().all(|step| step.wait.always())
    }

    /// What `check` says about the circle: the problem when it is never met, the warning otherwise.
    pub(crate) fn explain(&self) -> String {
        let steps: Vec<String> = self.steps.iter().map(|step| step.describe()).collect();
        let steps = match steps.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => String::new(),
        };
        if self.never_met() {
            return format!(
                "{steps}, so none of them can succeed first: each of their runs is skipped or never created. Remove one \
                 of these needs or links"
            );
        }
        let mut text = format!("{steps}, so none of them can succeed first");
        if self.steps.iter().any(|step| step.wait == Wait::SameDate { dated: true }) {
            text.push_str(" on a date every one of them has");
        }
        if self.steps.iter().any(|step| matches!(step.wait, Wait::Within(_))) {
            text.push_str(
                " until one of them runs with ignore_conditions, and none can again once one of these needs goes unmet",
            );
        }
        text
    }
}

/// Every circle of tasks waiting on each other through needs, or through needs and links; a circle
/// of links alone is a link cycle, which `check` reports on its own. One circle per group of tasks
/// that wait on each other, those that can never be met first.
pub(crate) fn wait_cycles(tasks: &BTreeMap<&'static str, RegisteredTask>) -> Vec<WaitCycle> {
    let steps = steps(tasks);
    let mut cycles = Vec::new();
    let mut in_never_met = BTreeSet::new();
    for only_always in [true, false] {
        let taken: Vec<Step> = steps.iter().copied().filter(|step| !only_always || step.wait.always()).collect();
        let waits_for = |task: &str| -> Vec<&'static str> {
            taken.iter().filter(|step| step.task == task).map(|step| step.waits_for).collect()
        };
        for component in components(tasks.keys().copied(), &waits_for) {
            if component.len() < 2 || component.iter().any(|task| in_never_met.contains(task)) {
                continue;
            }
            if let Some(cycle) = cycle_in(&component, &taken) {
                if only_always {
                    in_never_met.extend(component.iter().copied());
                }
                cycles.push(cycle);
            }
        }
    }
    cycles
}

/// Each task's waits on other tasks, leaving out what does not hold it back: any wait of or on a
/// task that is off, and a link when the task can start without that parent.
fn steps(tasks: &BTreeMap<&'static str, RegisteredTask>) -> Vec<Step> {
    let mut steps = Vec::new();
    for (&name, task) in tasks.iter().filter(|(_, task)| task.off().is_none()) {
        let on = |other: &str| tasks.get_key_value(other).filter(|(_, other)| other.off().is_none());
        for need in task.needs.iter().filter(|need| need.task != name) {
            let Some((&needed, needed_task)) = on(need.task) else { continue };
            let wait = match need.test {
                NeedTest::DoneOnSameDate => Wait::SameDate { dated: needed_task.spec.dates.is_some() },
                NeedTest::DoneWithin(within) => Wait::Within(within),
            };
            steps.push(Step { task: name, waits_for: needed, wait });
        }
        let Some((first, others)) = task.links.split_first() else { continue };
        if !task.schedules.is_empty() {
            continue;
        }
        for parent in first.parents.iter().filter(|parent| others.iter().all(|link| link.parents.contains(parent))) {
            if let Some((&parent, _)) = on(parent).filter(|(parent, _)| **parent != name) {
                steps.push(Step { task: name, waits_for: parent, wait: Wait::After });
            }
        }
    }
    steps
}

/// The shortest circle within `component` that starts with a need of its first task that has one.
fn cycle_in(component: &BTreeSet<&'static str>, steps: &[Step]) -> Option<WaitCycle> {
    let inside = |step: &&Step| component.contains(step.task) && component.contains(step.waits_for);
    let first = steps.iter().filter(inside).filter(|step| step.wait != Wait::After).min_by_key(|step| step.task)?;
    // Breadth first from the need's task back to where the need started.
    let mut came_from: BTreeMap<&str, Step> = BTreeMap::new();
    let mut queue = VecDeque::from([first.waits_for]);
    while let Some(at) = queue.pop_front() {
        if at == first.task {
            break;
        }
        for step in steps.iter().filter(inside).filter(|step| step.task == at) {
            if step.waits_for != first.waits_for && !came_from.contains_key(step.waits_for) {
                came_from.insert(step.waits_for, *step);
                queue.push_back(step.waits_for);
            }
        }
    }
    let mut back = Vec::new();
    let mut at = first.task;
    while at != first.waits_for {
        let step = came_from.get(at)?;
        back.push(*step);
        at = step.task;
    }
    back.reverse();
    Some(WaitCycle { steps: std::iter::once(*first).chain(back).collect() })
}
