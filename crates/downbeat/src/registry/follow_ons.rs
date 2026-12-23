//! The tasks that start after a task, as an indented list shows them.

use super::Registry;
use crate::pipeline::LinkSpec;

/// A task that starts after another, directly or through others.
#[derive(Debug)]
// Without the console only their number is read.
#[cfg_attr(not(feature = "console"), allow(dead_code))]
pub(crate) struct FollowOn<'a> {
    pub(crate) task: &'static str,
    /// How many links lead to it: 1 for a task that follows the first one.
    pub(crate) depth: usize,
    /// The task it is listed under.
    pub(crate) parent: &'static str,
    /// Its link from that task.
    pub(crate) link: &'a LinkSpec,
}

impl Registry {
    /// The tasks a run of `task` can lead to through links, each once, right after the task that starts it
    /// and before that task's other followers, as an indented list reads. One that is off is left out, with
    /// what only it leads to.
    pub(crate) fn follow_ons(&self, task: &'static str) -> Vec<FollowOn<'_>> {
        fn walk<'a>(registry: &'a Registry, parent: &'static str, depth: usize, found: &mut Vec<FollowOn<'a>>) {
            for child in registry.children_created(parent, false) {
                let task = child.spec.name;
                if found.iter().any(|follow_on| follow_on.task == task) {
                    continue;
                }
                // A task is a parent in at most one of a task's links.
                if let Some(link) = child.links.iter().find(|link| link.parents.contains(&parent)) {
                    found.push(FollowOn { task, depth, parent, link });
                    walk(registry, task, depth + 1, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(self, task, 1, &mut found);
        found
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::Value;

    use super::*;
    use crate::Definition;
    use crate::pipeline::{Parents, one_parent_ignored};
    use crate::state::LazyState;
    use crate::task::{RunsWith, Task, TaskSpec};

    macro_rules! tasks {
        ($($task:ident)+) => {$(
            #[allow(non_camel_case_types)]
            #[derive(Clone, Copy)]
            struct $task;
            impl Task for $task {
                type Input = ();
                type Output = ();
                const NAME: &'static str = stringify!($task);
            }
            impl RunsWith<()> for $task {
                fn spec(_: &Arc<LazyState<()>>) -> TaskSpec {
                    TaskSpec::function::<Self>(None, Arc::new(|_, _| Box::pin(async { Ok(Value::Null) })))
                }
            }
            impl Parents<()> for $task {
                fn into_link(self) -> LinkSpec {
                    one_parent_ignored(Self::NAME)
                }
            }
        )+};
    }
    tasks! { first left right both last off after_off }

    #[test]
    fn follow_ons_are_listed_depth_first_and_once() {
        let definition = Definition::new("UTC").pipeline("p", |p| {
            p.task(first);
            p.task(left).after(first);
            p.task(right).after(first);
            p.task(both).after((left, right));
            p.task(last).after(both);
            p.task(off).after(first).off_if(true, "not here");
            p.task(after_off).after(off);
        });
        let registry = Registry::build(definition).unwrap();
        let listed: Vec<_> =
            registry.follow_ons("first").iter().map(|found| (found.task, found.depth, found.parent)).collect();
        assert_eq!(listed, [("left", 1, "first"), ("both", 2, "left"), ("last", 3, "both"), ("right", 1, "first")]);
        assert!(registry.follow_ons("last").is_empty());
    }
}
