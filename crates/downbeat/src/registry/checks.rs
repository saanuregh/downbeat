//! The checks of a whole definition once every pipeline is read: links, needs, cycles, joins, the
//! dependencies tasks take, and the schedule options that need a dates rule.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::dependencies::Dependencies;
use crate::pipeline::NeedTest;
use crate::schedule::CompiledSchedule;

use super::{Problems, RegisteredTask};

/// Checks links and needs, and returns each task's children.
pub(super) fn check_graph(
    tasks: &BTreeMap<&'static str, RegisteredTask>,
    problems: &mut Problems,
) -> HashMap<&'static str, Vec<&'static str>> {
    let mut children: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
    for (name, task) in tasks {
        if let Some(link) = &task.link {
            for parent in &link.parents {
                if tasks.contains_key(parent) {
                    children.entry(parent).or_default().push(name);
                } else {
                    problems.add(
                        *name,
                        format!("its parent '{parent}' is named in no pipeline; add pipeline.task({parent})"),
                    );
                }
            }
            let distinct: BTreeSet<_> = link.parents.iter().collect();
            if distinct.len() != link.parents.len() {
                problems.add(*name, "a parent is listed twice");
            }
        }
        for need in &task.needs {
            if !tasks.contains_key(need.task) {
                problems.add(*name, format!("it needs '{}', which is named in no pipeline", need.task));
            } else if matches!(need.test, NeedTest::DoneOnSameDate)
                && let Some(undated) = [*name, need.task].into_iter().find(|task| !tasks[task].spec.dated)
            {
                problems.add(*name, format!("done_on_same_date() needs both tasks dated, and {undated} is not"));
            }
        }
    }
    for list in children.values_mut() {
        list.sort_unstable();
    }

    // Cycles: walk from every task; a task met again on the current path closes a cycle.
    let parents_of = |name: &str| -> Vec<&'static str> {
        tasks.get(name).and_then(|task| task.link.as_ref()).map_or_default(|link| link.parents.clone())
    };
    let mut cyclic = BTreeSet::new();
    for start in tasks.keys() {
        let mut stack = vec![(*start, vec![*start])];
        while let Some((at, path)) = stack.pop() {
            for parent in parents_of(at) {
                if parent == *start {
                    cyclic.insert(*start);
                } else if !path.contains(&parent) {
                    let mut next = path.clone();
                    next.push(parent);
                    stack.push((parent, next));
                }
            }
        }
    }
    for name in &cyclic {
        problems.add(*name, "its links form a cycle");
    }

    // Joins: every parent must be downstream of one common task, so they can end in one chain.
    for (name, task) in tasks {
        let Some(link) = &task.link else { continue };
        if link.parents.len() < 2 {
            continue;
        }
        let mut common: Option<BTreeSet<&str>> = None;
        for parent in &link.parents {
            let ancestors = ancestors_and_self(parent, &parents_of);
            common = Some(match common {
                None => ancestors,
                Some(so_far) => so_far.intersection(&ancestors).copied().collect(),
            });
        }
        if common.is_some_and(|set| set.is_empty()) {
            problems.add(*name, "its parents can never end in the same chain: they share no first task. Give them a common first task (see the pipelines chapter)");
        }
    }
    children
}

fn ancestors_and_self<'a>(name: &'a str, parents_of: &impl Fn(&str) -> Vec<&'static str>) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::from([name]);
    let mut stack = vec![name];
    while let Some(at) = stack.pop() {
        for parent in parents_of(at) {
            if seen.insert(parent) {
                stack.push(parent);
            }
        }
    }
    seen
}

/// For a task with no input, whose first missing dependency may be the input written by
/// reference: the macro cannot tell an input from a dependency.
fn if_an_input(task: &RegisteredTask, dependency: &crate::dependencies::Dependency) -> String {
    if task.spec.takes_input || task.spec.dependencies.first() != Some(dependency) {
        return String::new();
    }
    format!(", or if it is the task's input, take it by value: `{0}`, not `&{0}`", dependency.type_name)
}

pub(super) fn check_dependencies(
    tasks: &BTreeMap<&'static str, RegisteredTask>,
    dependencies: &Dependencies,
    problems: &mut Problems,
) {
    for (name, task) in tasks {
        for dependency in &task.spec.dependencies {
            if !dependencies.provides(*dependency) {
                problems.add(
                    *name,
                    format!(
                        "it takes &{} but the definition does not provide one; add definition.provide(…){}",
                        dependency.type_name,
                        if_an_input(task, dependency)
                    ),
                );
            }
        }
    }
}

/// `.only_after_task_dates()` needs a task with a dates rule.
pub(super) fn check_only_after_task_dates(
    tasks: &BTreeMap<&'static str, RegisteredTask>,
    schedules: &BTreeMap<String, CompiledSchedule>,
    problems: &mut Problems,
) {
    for (name, schedule) in schedules.iter().filter(|(_, schedule)| schedule.only_after_task_dates) {
        if tasks.get(schedule.task).is_some_and(|task| task.spec.dates.is_none()) {
            problems.add(
                schedule.task,
                format!(
                    "its schedule {name} has .only_after_task_dates(), but the task has no dates rule, so every day is one of its dates: give it a dates rule, or remove the option"
                ),
            );
        }
    }
}
