//! The checks of a whole definition once every pipeline is read: links, needs, cycles, joins, the
//! dependencies jobs and rules take, and the schedule options that need a dates rule.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::dependencies::Dependencies;
use crate::pipeline::NeedTest;
use crate::schedule::CompiledSchedule;

use super::{Problems, RegisteredJob};

/// Checks links and needs, and returns each job's children.
pub(super) fn check_graph(
    jobs: &BTreeMap<&'static str, RegisteredJob>,
    problems: &mut Problems,
) -> HashMap<&'static str, Vec<&'static str>> {
    let mut children: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
    for (name, job) in jobs {
        if let Some(link) = &job.link {
            for parent in &link.parents {
                if jobs.contains_key(parent) {
                    children.entry(parent).or_default().push(name);
                } else {
                    problems.add(
                        *name,
                        format!("its parent '{parent}' is named in no pipeline; add pipeline.job({parent})"),
                    );
                }
            }
            let distinct: BTreeSet<_> = link.parents.iter().collect();
            if distinct.len() != link.parents.len() {
                problems.add(*name, "a parent is listed twice");
            }
        }
        for need in &job.needs {
            if !jobs.contains_key(need.job) {
                problems.add(*name, format!("it needs '{}', which is named in no pipeline", need.job));
            } else if matches!(need.test, NeedTest::DoneFor(_)) && !jobs[need.job].spec.takes_input {
                problems
                    .add(*name, format!("'{}' takes no input; use done_within(…) instead of done_for(…)", need.job));
            } else if matches!(need.test, NeedTest::DoneOnSameDate)
                && let Some(undated) = [*name, need.job].into_iter().find(|job| !jobs[job].spec.dated)
            {
                problems.add(*name, format!("done_on_same_date() needs both jobs dated, and {undated} is not"));
            }
        }
    }
    for list in children.values_mut() {
        list.sort_unstable();
    }

    // Cycles: walk from every job; a job met again on the current path closes a cycle.
    let parents_of = |name: &str| -> Vec<&'static str> {
        jobs.get(name).and_then(|job| job.link.as_ref()).map_or_default(|link| link.parents.clone())
    };
    let mut cyclic = BTreeSet::new();
    for start in jobs.keys() {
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

    // Joins: every parent must be downstream of one common job, so they can end in one chain.
    for (name, job) in jobs {
        let Some(link) = &job.link else { continue };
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
            problems.add(*name, "its parents can never end in the same chain: they share no first job. Give them a common first job (see the pipelines chapter)");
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

/// For a job with no input, whose first missing dependency may be the input written by
/// reference: the macro cannot tell an input from a dependency.
fn if_an_input(job: &RegisteredJob, dependency: &crate::dependencies::Dependency) -> String {
    if job.spec.takes_input || job.spec.dependencies.first() != Some(dependency) {
        return String::new();
    }
    format!(", or if it is the job's input, take it by value: `{0}`, not `&{0}`", dependency.type_name)
}

pub(super) fn check_dependencies(
    jobs: &BTreeMap<&'static str, RegisteredJob>,
    schedules: &BTreeMap<String, CompiledSchedule>,
    dependencies: &Dependencies,
    problems: &mut Problems,
) {
    for (name, job) in jobs {
        if let Some(rule) = &job.dates
            && job.dates_from.is_none()
            && !dependencies.provides(rule.dependency)
        {
            problems.add(
                *name,
                format!(
                    "its dates rule {} takes &{} but the definition does not provide one",
                    rule.name, rule.dependency.type_name
                ),
            );
        }
        let time_rules = [("not_before", &job.spec.not_before), ("not_after", &job.spec.not_after)];
        for (what, rule) in time_rules {
            if let Some(rule) = rule
                && !dependencies.provides(rule.dependency)
            {
                problems.add(
                    *name,
                    format!(
                        "its {what} rule {} takes &{} but the definition does not provide one",
                        rule.name, rule.dependency.type_name
                    ),
                );
            }
        }
        for dependency in &job.spec.dependencies {
            if !dependencies.provides(*dependency) {
                problems.add(
                    *name,
                    format!(
                        "it takes &{} but the definition does not provide one; add definition.provide(…){}",
                        dependency.type_name,
                        if_an_input(job, dependency)
                    ),
                );
            }
        }
    }
    for (name, schedule) in schedules {
        if let Some(rule) = &schedule.day_rule
            && !dependencies.provides(rule.dependency)
        {
            problems.add(
                name,
                format!(
                    "its day rule {} takes &{} but the definition does not provide one",
                    rule.name, rule.dependency.type_name
                ),
            );
        }
    }
}

/// `.only_after_job_dates()` needs a job with a dates rule, its own or its parents'.
pub(super) fn check_only_after_job_dates(
    jobs: &BTreeMap<&'static str, RegisteredJob>,
    schedules: &BTreeMap<String, CompiledSchedule>,
    problems: &mut Problems,
) {
    for (name, schedule) in schedules.iter().filter(|(_, schedule)| schedule.only_after_job_dates) {
        if jobs.get(schedule.job).is_some_and(|job| job.dates.is_none()) {
            problems.add(
                schedule.job,
                format!(
                    "its schedule {name} has .only_after_job_dates(), but the job has no dates rule of its own or its parents', so every day is one of its dates: give it a dates rule, or remove the option"
                ),
            );
        }
    }
}
