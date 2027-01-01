//! The checks of a whole definition once every pipeline is read: links, needs, task waits, cycles
//! and joins.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::waits::wait_cycles;
use super::{NAME_CHARACTERS, Problems, RegisteredTask};
use crate::access::Access;
use crate::pipeline::FactTest;
use crate::units::format_duration;

/// Checks links, needs and task waits, and returns each task's children.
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
            if need.test == FactTest::DoneWithin(std::time::Duration::ZERO) {
                problems.add(*name, format!("it needs {} done within 0s, which is never true", need.task));
            }
            match tasks.get(need.task) {
                None => problems.add(*name, format!("it needs '{}', which is named in no pipeline", need.task)),
                // A need for the same date is met on a date the needed task does not have, as for an
                // off date; one within a time could never be met.
                Some(needed)
                    if task.off().is_none()
                        && let FactTest::DoneWithin(within) = need.test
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
        for wait in task.waits.iter().filter(|wait| !tasks.contains_key(wait.task)) {
            problems.add(*name, format!("it waits for '{}', which is named in no pipeline", wait.task));
        }
    }
    for list in children.values_mut() {
        list.sort_unstable();
        list.dedup();
    }

    for name in cyclic_tasks(tasks) {
        problems.add(name, "its links form a cycle");
    }
    for cycle in wait_cycles(tasks).iter().filter(|cycle| cycle.never_met()) {
        problems.add(cycle.subject(), cycle.explain());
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
                problems.add(
                    *name,
                    "its parents can never end in the same chain: they share no first task, and it starts only once \
                     all of them have succeeded in one chain. Link each parent, directly or through other tasks, after \
                     one common first task",
                );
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
                        "its links after {} and after {} share the task '{shared}', so one chain could create it twice, \
                         once through each link. Give each link parents that no one task leads to, so a chain reaches \
                         it through one link at most",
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

/// Every task that belongs to a directed cycle in the parent links: one in a group of tasks that
/// lead to each other, or one that is its own parent.
fn cyclic_tasks(tasks: &BTreeMap<&'static str, RegisteredTask>) -> BTreeSet<&'static str> {
    let parents = |name: &str| -> Vec<&'static str> {
        tasks
            .get(name)
            .map_or_default(RegisteredTask::parents)
            .into_iter()
            .filter(|parent| tasks.contains_key(parent))
            .collect()
    };
    let mut cyclic: BTreeSet<&'static str> =
        components(tasks.keys().copied(), &parents).into_iter().filter(|group| group.len() > 1).flatten().collect();
    cyclic.extend(tasks.keys().copied().filter(|name| parents(name).contains(name)));
    cyclic
}

/// The strongly connected groups of `nodes` along the edges `next` gives, each node in one: the
/// nodes that each lead to every other one of the group, in O(V + E) by Tarjan's algorithm.
pub(super) fn components(
    nodes: impl Iterator<Item = &'static str>,
    next: &dyn Fn(&str) -> Vec<&'static str>,
) -> Vec<BTreeSet<&'static str>> {
    struct Tarjan<'a> {
        next: &'a dyn Fn(&str) -> Vec<&'static str>,
        next_index: usize,
        indices: BTreeMap<&'static str, usize>,
        lowlink: BTreeMap<&'static str, usize>,
        stack: Vec<&'static str>,
        on_stack: BTreeSet<&'static str>,
        components: Vec<BTreeSet<&'static str>>,
    }

    impl Tarjan<'_> {
        fn visit(&mut self, node: &'static str) {
            let index = self.next_index;
            self.next_index += 1;
            self.indices.insert(node, index);
            self.lowlink.insert(node, index);
            self.stack.push(node);
            self.on_stack.insert(node);

            for to in (self.next)(node) {
                if !self.indices.contains_key(to) {
                    self.visit(to);
                    let low = self.lowlink[node].min(self.lowlink[to]);
                    self.lowlink.insert(node, low);
                } else if self.on_stack.contains(to) {
                    let low = self.lowlink[node].min(self.indices[to]);
                    self.lowlink.insert(node, low);
                }
            }

            if self.lowlink[node] == index {
                let mut component = BTreeSet::new();
                while let Some(member) = self.stack.pop() {
                    self.on_stack.remove(member);
                    component.insert(member);
                    if member == node {
                        break;
                    }
                }
                self.components.push(component);
            }
        }
    }

    let mut state = Tarjan {
        next,
        next_index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        components: Vec::new(),
    };
    for name in nodes {
        if !state.indices.contains_key(name) {
            state.visit(name);
        }
    }
    state.components
}

/// Validates and registers custom roles from [`crate::Definition::role`].
pub(super) fn register_roles(
    defined: Vec<(String, Access)>,
    has_access_for: bool,
    problems: &mut Problems,
) -> BTreeMap<String, Access> {
    if has_access_for && !defined.is_empty() {
        problems
            .add("access_for", "Definition::role cannot be combined with Definition::access_for; use one or the other");
    }
    let mut roles = BTreeMap::new();
    for (name, access) in defined {
        let subject = if name.is_empty() { "role".to_owned() } else { format!("role '{name}'") };
        let name_problem = if !crate::task::is_name(&name) {
            Some(format!("a role's name has only {NAME_CHARACTERS} and cannot be empty"))
        } else if crate::access::role_set::is_reserved_role_name(&name) {
            Some("reserved role name; `viewer`, `operator`, and `admin` are built in".to_owned())
        } else if roles.contains_key(&name) {
            Some("two roles have this name; keep one".to_owned())
        } else {
            None
        };
        if access.is_none() {
            problems.add(&subject, "a role must grant view permission or at least one action");
        }
        if let Some(problem) = name_problem {
            problems.add(&subject, problem);
        } else if !access.is_none() {
            roles.insert(name, access);
        }
    }
    roles
}
