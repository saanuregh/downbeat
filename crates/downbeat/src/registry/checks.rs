//! The checks of a whole definition once every pipeline is read: links, needs, cycles and joins.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::{Problems, RegisteredTask};
use crate::pipeline::NeedTest;
use crate::units::format_duration;

/// Checks links and needs, and returns each task's children.
pub(super) fn check_graph(
    tasks: &BTreeMap<&'static str, RegisteredTask>,
    problems: &mut Problems,
) -> HashMap<&'static str, Vec<&'static str>> {
    let mut children: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
    for (name, task) in tasks {
        for link in &task.links {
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
            match tasks.get(need.task) {
                None => problems.add(*name, format!("it needs '{}', which is named in no pipeline", need.task)),
                // A need for the same date is met on a date the needed task does not have, as for an
                // off date; one within a time could never be met.
                Some(needed)
                    if task.off().is_none()
                        && let NeedTest::DoneWithin(within) = need.test
                        && let Some(reason) = needed.off() =>
                {
                    problems.add(
                        *name,
                        format!(
                            "it needs {} done within {}, but {}",
                            need.task,
                            format_duration(within),
                            crate::reasons::off(need.task, reason)
                        ),
                    );
                }
                Some(_) => {}
            }
        }
    }
    for list in children.values_mut() {
        list.sort_unstable();
        list.dedup();
    }

    // Cycles: Tarjan strongly connected components in O(V + E). A task is in a cycle when its
    // component has more than one task or it has a self-loop.
    for name in cyclic_tasks(tasks) {
        problems.add(name, "its links form a cycle");
    }
    let parents_of = |name: &str| -> Vec<&'static str> { tasks.get(name).map_or_default(RegisteredTask::parents) };

    // Joins: every parent must be downstream of one common task, so they can end in one chain.
    for (name, task) in tasks {
        for link in task.links.iter().filter(|link| link.parents.len() >= 2) {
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
    }

    for (name, task) in tasks {
        check_alternatives(name, task, &parents_of, problems);
    }
    children
}

/// A child's links are alternatives: a chain reaches the child through at most one of them. So a
/// task is a parent in one link only, and no task leads to the parents of two links, because one
/// chain could then create the child once through each.
fn check_alternatives(
    name: &str,
    task: &RegisteredTask,
    parents_of: &impl Fn(&str) -> Vec<&'static str>,
    problems: &mut Problems,
) {
    let reached: Vec<BTreeSet<&str>> = task
        .links
        .iter()
        .map(|link| link.parents.iter().flat_map(|parent| ancestors_and_self(parent, parents_of)).collect())
        .collect();
    for (index, link) in task.links.iter().enumerate() {
        for (other_index, other) in task.links.iter().enumerate().skip(index + 1) {
            if let Some(parent) = link.parents.iter().find(|parent| other.parents.contains(parent)) {
                problems.add(name, format!("'{parent}' is a parent in two of its links; name it in one of them"));
            } else if let Some(shared) = reached[index].intersection(&reached[other_index]).next() {
                problems.add(
                    name,
                    format!(
                        "its links after {} and after {} share the task '{shared}', so one chain could create it twice. Give each link parents that no one task leads to (see the pipelines chapter)",
                        link.parents.join(" and "),
                        other.parents.join(" and ")
                    ),
                );
            }
        }
    }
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

/// Every task that belongs to a directed cycle in the parent links, in O(V + E) via Tarjan's SCC.
fn cyclic_tasks(tasks: &BTreeMap<&'static str, RegisteredTask>) -> BTreeSet<&'static str> {
    struct Tarjan<'a> {
        tasks: &'a BTreeMap<&'static str, RegisteredTask>,
        next_index: usize,
        indices: BTreeMap<&'static str, usize>,
        lowlink: BTreeMap<&'static str, usize>,
        stack: Vec<&'static str>,
        on_stack: BTreeSet<&'static str>,
        cyclic: BTreeSet<&'static str>,
    }

    impl Tarjan<'_> {
        fn visit(&mut self, node: &'static str) {
            let index = self.next_index;
            self.next_index += 1;
            self.indices.insert(node, index);
            self.lowlink.insert(node, index);
            self.stack.push(node);
            self.on_stack.insert(node);

            let parents = self.tasks.get(node).map_or_default(RegisteredTask::parents);
            for parent in parents {
                if !self.tasks.contains_key(parent) {
                    continue;
                }
                if parent == node {
                    self.cyclic.insert(node);
                }
                if !self.indices.contains_key(parent) {
                    self.visit(parent);
                    let low = self.lowlink[node].min(self.lowlink[parent]);
                    self.lowlink.insert(node, low);
                } else if self.on_stack.contains(parent) {
                    let low = self.lowlink[node].min(self.indices[parent]);
                    self.lowlink.insert(node, low);
                }
            }

            if self.lowlink[node] == index {
                let mut component = Vec::new();
                while let Some(member) = self.stack.pop() {
                    self.on_stack.remove(member);
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                if component.len() > 1 {
                    self.cyclic.extend(component);
                }
            }
        }
    }

    let mut state = Tarjan {
        tasks,
        next_index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        cyclic: BTreeSet::new(),
    };
    for &name in tasks.keys() {
        if !state.indices.contains_key(name) {
            state.visit(name);
        }
    }
    state.cyclic
}
