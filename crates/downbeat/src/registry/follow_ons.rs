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
        self.follow_ons_of_a_run(task, false)
    }

    /// The same for a run that may be a dry run, which leaves out the tasks that take none.
    pub(crate) fn follow_ons_of_a_run(&self, task: &'static str, dry_run: bool) -> Vec<FollowOn<'_>> {
        fn walk<'a>(
            registry: &'a Registry,
            parent: &'static str,
            dry_run: bool,
            depth: usize,
            found: &mut Vec<FollowOn<'a>>,
        ) {
            for child in registry.children_created(parent, dry_run) {
                let task = child.spec.name;
                if found.iter().any(|follow_on| follow_on.task == task) {
                    continue;
                }
                // A task is a parent in at most one of a task's links.
                if let Some(link) = child.links.iter().find(|link| link.parents.contains(&parent)) {
                    found.push(FollowOn { task, depth, parent, link });
                    walk(registry, task, dry_run, depth + 1, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(self, task, dry_run, 1, &mut found);
        found
    }

    /// Every task a run of `task` may come after, through links, and `task` itself.
    #[cfg(feature = "console")]
    pub(crate) fn led_to_by(&self, task: &'static str) -> Vec<&'static str> {
        let mut found = vec![task];
        let mut next = 0;
        while let Some(name) = found.get(next).copied() {
            next += 1;
            for parent in self.task(name).into_iter().flat_map(super::RegisteredTask::parents) {
                if !found.contains(&parent) {
                    found.push(parent);
                }
            }
        }
        found
    }

    /// Whether a success for a later date settles an earlier one that is not done: the task only ever works for
    /// its latest date, or no task of its chains, before or after it, takes the date.
    #[cfg(feature = "console")]
    pub(crate) fn only_the_newest_date_matters(&self, task: &'static str) -> bool {
        let latest_only = |name: &str| self.task(name).is_some_and(|task| task.spec.latest_date_only);
        // One that only works for its latest date has nothing to do for an earlier one, whatever leads to it.
        let works_for_each =
            |name: &&'static str| !latest_only(name) && self.task(name).is_some_and(|task| task.spec.reads_date);
        latest_only(task) || !self.led_to_by(task).iter().chain(&self.reachable_from(task)).any(works_for_each)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Definition;

    stub_tasks! {
        first: () => (), left: () => (), right: () => (), both: () => (), last: () => (), off: () => (),
        after_off: () => (),
    }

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

    #[cfg(feature = "console")]
    #[test]
    fn a_date_taken_anywhere_in_a_chain_makes_every_date_of_it_matter() {
        let definition = Definition::new("UTC").pipeline("p", |p| {
            p.task(first);
            p.task(left).after(first);
            p.task(last).after(left);
            p.task(right);
        });
        let mut registry = Registry::build(definition).unwrap();
        assert!(["first", "left", "last", "right"].iter().all(|task| registry.only_the_newest_date_matters(task)));
        for taker in ["first", "left", "last"] {
            registry.tasks.get_mut(taker).unwrap().spec.reads_date = true;
            for task in ["first", "left", "last"] {
                assert!(!registry.only_the_newest_date_matters(task), "{taker} takes the date, {task} is in its chain");
            }
            assert!(registry.only_the_newest_date_matters("right"), "in no chain with it");
            registry.tasks.get_mut(taker).unwrap().spec.reads_date = false;
        }
        registry.tasks.get_mut("last").unwrap().spec.reads_date = true;
        registry.tasks.get_mut("last").unwrap().spec.latest_date_only = true;
        for task in ["first", "last"] {
            assert!(registry.only_the_newest_date_matters(task), "{task}: `last` skips an older date anyway");
        }
    }
}
