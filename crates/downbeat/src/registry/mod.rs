//! The registry: a definition with its pipelines run and everything checked, as every engine
//! process uses it. Building it is what `check` does; a role refuses to start if it finds problems.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono_tz::Tz;

use crate::definition::{Definition, Migrations, OnEvent, Redact, Settings};
use crate::dependencies::Dependencies;
use crate::job::{JobSpec, ProgramEnv};
use crate::pipeline::{Condition, Entry, LinkSpec, NeedSpec, Pipeline};
use crate::schedule::compile;
use crate::schedule::{CompiledSchedule, DatesRule, ScheduleSpec, unnamed};

mod checks;
mod dates;

use checks::{check_dependencies, check_graph, check_only_after_job_dates};

/// A job with everything the pipelines say about it.
pub(crate) struct RegisteredJob {
    pub(crate) spec: JobSpec,
    pub(crate) pipeline: String,
    pub(crate) link: Option<LinkSpec>,
    pub(crate) needs: Vec<NeedSpec>,
    pub(crate) conditions: Vec<Condition>,
    /// The names of its schedules in this environment.
    pub(crate) schedules: Vec<String>,
    /// Which dates the job has: its own `dates` rule, or for a dated follower the rule it takes
    /// from `dates_from`; every date without either.
    pub(crate) dates: Option<DatesRule>,
    /// The parent whose rule `dates` is, for a dated follower without a `dates` rule of its own.
    pub(crate) dates_from: Option<&'static str>,
    /// The job exists in this environment: it has no `environments`, they name this one, or the
    /// registry is built for no environment (`check`, the test kit).
    pub(crate) present_here: bool,
}

/// Everything an engine process needs from the definition, checked.
pub(crate) struct Registry {
    pub(crate) zone: Tz,
    pub(crate) environment: Option<String>,
    pub(crate) jobs: BTreeMap<&'static str, RegisteredJob>,
    /// Schedules active in this environment, by name.
    pub(crate) schedules: BTreeMap<String, CompiledSchedule>,
    /// Schedules limited to other environments, by name: the test kit tells them from a typo.
    pub(crate) schedules_elsewhere: BTreeSet<String>,
    /// For each job, the jobs linked after it.
    pub(crate) children: HashMap<&'static str, Vec<&'static str>>,
    /// Each pipeline's jobs, in the order its function names them.
    pub(crate) pipelines: BTreeMap<String, Vec<&'static str>>,
    pub(crate) dependencies: Arc<Dependencies>,
    pub(crate) on_event: Option<OnEvent>,
    pub(crate) log_link: Option<String>,
    pub(crate) redact: Option<Redact>,
    pub(crate) program_env: ProgramEnv,
    pub(crate) settings: Settings,
    pub(crate) migrations: Migrations,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("zone", &self.zone)
            .field("environment", &self.environment)
            .field("jobs", &self.jobs.keys().collect::<Vec<_>>())
            .field("schedules", &self.schedules.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Something `check` rejects, with the job or schedule it is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Problem {
    pub(crate) subject: String,
    pub(crate) message: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.subject, self.message)
    }
}

impl Registry {
    /// Runs the definition's pipelines and checks the result. `environment` selects which
    /// schedules exist; `None` keeps every schedule (for `check`).
    /// [`Registry::build`], with the problems as one readable error, as every entry point that
    /// cannot go on without a registry reports them.
    pub(crate) fn build_or_explain(
        definition: Definition,
        environment: Option<&str>,
    ) -> Result<Registry, crate::Error> {
        Registry::build(definition, environment).map_err(|problems| crate::Error::Definition {
            problems: problems.iter().map(ToString::to_string).collect(),
        })
    }

    pub(crate) fn build(definition: Definition, environment: Option<&str>) -> Result<Registry, Vec<Problem>> {
        let mut problems = Problems::default();
        let zone = parse_zone(&definition.zone, "definition", &mut problems);
        if let Some(environment) = environment
            && !definition.environments.iter().any(|known| known == environment)
            && !definition.environments.is_empty()
        {
            problems.add("definition", format!("environment '{environment}' is not one the definition lists"));
        }

        let mut jobs: BTreeMap<&'static str, RegisteredJob> = BTreeMap::new();
        let mut pipelines = BTreeMap::new();
        let mut schedules = BTreeMap::new();
        let mut schedules_elsewhere = BTreeSet::new();
        for (name, describe) in &definition.pipelines {
            let mut pipeline = Pipeline::new(name);
            describe(&mut pipeline);
            if pipelines.contains_key(name) {
                problems.add(name, "two pipelines have this name");
            }
            let mut names = Vec::new();
            for entry in pipeline.entries {
                let job_name = entry.job.name;
                names.push(job_name);
                if let Some(existing) = jobs.get(job_name) {
                    problems.add(
                        job_name,
                        format!(
                            "named in pipeline '{}' and again in '{name}'; a job belongs to one pipeline",
                            existing.pipeline
                        ),
                    );
                    continue;
                }
                let registered = register(
                    entry,
                    name,
                    zone,
                    &definition,
                    environment,
                    (&mut schedules, &mut schedules_elsewhere),
                    &mut problems,
                );
                jobs.insert(job_name, registered);
            }
            pipelines.insert(name.clone(), names);
        }

        let mut compiled_names = std::collections::HashSet::new();
        for compiled in crate::job::compiled_jobs() {
            if !compiled_names.insert(compiled) {
                problems.add(
                    compiled,
                    "two jobs in this binary have this name; give one of them another with name = \"…\"",
                );
            }
            if !jobs.contains_key(compiled) {
                problems.add(compiled, format!("no pipeline names this job; add pipeline.job({compiled}) to the pipeline it belongs to, or remove it"));
            }
        }
        let children = check_graph(&jobs, &mut problems);
        dates::inherit_dates(&mut jobs, &mut problems);
        // Only once the dates are inherited is it known which jobs have none.
        check_only_after_job_dates(&jobs, &schedules, &mut problems);
        check_dependencies(&jobs, &schedules, &definition.dependencies, &mut problems);
        if let Some(problem) = definition.settings.shutdown_problem() {
            problems.add("settings", problem);
        }
        for problem in definition.settings.timing_problems() {
            problems.add("settings", problem);
        }
        for type_name in definition.dependencies.provided_twice() {
            problems.add(
                "definition",
                format!("{type_name} is provided twice; the last replaces the first, so remove one"),
            );
        }

        if !problems.0.is_empty() {
            let mut list: Vec<Problem> = problems.0.into_iter().collect();
            list.sort();
            return Err(list);
        }
        Ok(Registry {
            zone,
            environment: environment.map(str::to_owned),
            jobs,
            schedules,
            schedules_elsewhere,
            children,
            pipelines,
            dependencies: Arc::new(definition.dependencies),
            on_event: definition.on_event,
            log_link: definition.log_link,
            redact: definition.redact,
            program_env: definition.program_env,
            settings: definition.settings,
            migrations: definition.migrations,
        })
    }

    /// How long a job's call has to stop once asked: its own `kill_grace`, or the definition's.
    pub(crate) fn kill_grace(&self, job: &RegisteredJob) -> std::time::Duration {
        job.spec.policy.kill_grace.unwrap_or(self.settings.kill_grace)
    }

    /// The reaper takes a run back only after its lease has been expired this long: the longest
    /// grace of any job and ten seconds, so the old worker has killed its copy by then.
    pub(crate) fn reaper_margin(&self) -> std::time::Duration {
        let longest = self.jobs.values().map(|job| self.kill_grace(job)).fold(self.settings.kill_grace, std::cmp::max);
        longest + std::time::Duration::from_secs(10)
    }

    /// Shutdown keeps this long to release runs back to the queue.
    pub(crate) fn release_time() -> std::time::Duration {
        Settings::RELEASE_TIME
    }

    pub(crate) fn job(&self, name: &str) -> Option<&RegisteredJob> {
        self.jobs.get(name)
    }

    /// The names of every job, for the claim's "jobs this worker knows".
    pub(crate) fn job_names(&self) -> Vec<String> {
        self.jobs.keys().map(|name| (*name).to_owned()).collect()
    }

    /// The link to a run's logs.
    pub(crate) fn log_link_for(&self, run_id: uuid::Uuid) -> Option<String> {
        self.log_link.as_ref().map(|template| template.replace("{run_id}", &run_id.to_string()))
    }
}

#[derive(Default)]
pub(crate) struct Problems(BTreeSet<Problem>);

impl Problems {
    pub(crate) fn add(&mut self, subject: impl Into<String>, message: impl Into<String>) {
        self.0.insert(Problem { subject: subject.into(), message: message.into() });
    }
}

pub(crate) fn parse_zone(zone: &str, subject: &str, problems: &mut Problems) -> Tz {
    if zone.is_empty() {
        problems.add(subject, "no zone is set; give Definition::new(\"Area/City\") one (there is no implicit UTC)");
        return chrono_tz::UTC;
    }
    zone.parse().unwrap_or_else(|_| {
        problems.add(subject, format!("'{zone}' is not a time zone; use an IANA name such as Asia/Kolkata"));
        chrono_tz::UTC
    })
}

fn register(
    entry: Entry,
    pipeline: &str,
    zone: Tz,
    definition: &Definition,
    environment: Option<&str>,
    (schedules, schedules_elsewhere): (&mut BTreeMap<String, CompiledSchedule>, &mut BTreeSet<String>),
    problems: &mut Problems,
) -> RegisteredJob {
    let job_name = entry.job.name;
    if entry.job.if_changed && !entry.job.takes_input {
        problems.add(job_name, "if_changed needs a job that takes an input; with none, every run is the same");
    }
    let job_environments = entry.job.environments;
    check_job_environments(job_name, job_environments, &definition.environments, problems);
    let present_here = match (job_environments, environment) {
        (Some(listed), Some(current)) => listed.contains(&current),
        _ => true,
    };
    let mut names = Vec::new();
    for (index, mut schedule) in entry.schedules.into_iter().enumerate() {
        let name = compile::name_of(&schedule, job_name, problems);
        if index > 0 && schedule.name.is_none() && schedule.name_suffix.is_none() {
            problems.add(job_name, "a job's second schedule needs a name: add .named(\"…\")");
        }
        if schedule.for_previous_date && !entry.job.dated {
            problems.add(
                job_name,
                format!("its schedule {name} has .for_previous_date(), which needs a dated job: {DATED_HOW}"),
            );
        }
        if schedule.only_after_job_dates && !schedule.for_previous_date {
            problems.add(
                job_name,
                format!(
                    "its schedule {name} has .only_after_job_dates(), which needs .for_previous_date(): add it, so each run is for the day before"
                ),
            );
        }
        if let Some(listed) = job_environments {
            keep_inside_job_environments(&name, &mut schedule, listed, problems);
        }
        compile::check_variants(&name, &schedule, &definition.environments, problems);
        if let Some(environments) = &schedule.environments {
            if environments.is_empty() {
                problems.add(
                    &name,
                    "its environment list is empty, so it never fires: name environments or remove the schedule",
                );
            }
            for unknown in environments.iter().filter(|e| !definition.environments.contains(e)) {
                problems.add(&name, format!("environment '{unknown}' is not one the definition lists"));
            }
            if environment.is_some_and(|current| !environments.iter().any(|e| e == current)) {
                schedules_elsewhere.insert(name);
                continue;
            }
        }
        let from_inputs = schedule.name_suffix.is_some();
        if let Some(compiled) = compile::compile(&name, job_name, schedule, zone, environment, problems) {
            if schedules.insert(name.clone(), compiled).is_some() {
                problems.add(
                    &name,
                    if from_inputs {
                        "for_each_input gave two inputs this name; each input's text must differ"
                    } else {
                        "two schedules have this name"
                    },
                );
            }
            names.push(name);
        }
    }
    if entry.needs.iter().any(|need| need.job == job_name) {
        problems.add(job_name, "a job cannot need itself");
    }
    let dates = ("dates rule", entry.job.dates.as_ref().map(|rule| &rule.name));
    let not_before = ("not_before rule", entry.job.not_before.as_ref().map(|rule| &rule.name));
    let not_after = ("not_after rule", entry.job.not_after.as_ref().map(|rule| &rule.name));
    let tests = entry.conditions.iter().map(|condition| ("only_if test", Some(&condition.name)));
    for (what, name) in [dates, not_before, not_after].into_iter().chain(tests) {
        if let Some(problem) = name.and_then(|name| unnamed(what, name)) {
            problems.add(job_name, problem);
        }
    }
    for problem in entry.job.policy.problems() {
        problems.add(job_name, problem);
    }
    RegisteredJob {
        dates: entry.job.dates.clone(),
        spec: entry.job,
        pipeline: pipeline.to_owned(),
        link: entry.link,
        needs: entry.needs,
        conditions: entry.conditions,
        schedules: names,
        dates_from: None,
        present_here,
    }
}

/// A schedule of a job with `environments` exists only where its job does: without a list of its
/// own it takes the job's, and its own list must stay inside the job's.
fn keep_inside_job_environments(name: &str, schedule: &mut ScheduleSpec, listed: &[&str], problems: &mut Problems) {
    match &schedule.environments {
        Some(own) => {
            for outside in own.iter().filter(|e| !listed.contains(&e.as_str())) {
                problems.add(
                    name,
                    format!(
                        "it is limited to {outside}, where its job does not exist: remove {outside} from its .in_environments(…) or add it to the job's environments"
                    ),
                );
            }
        }
        None if !listed.is_empty() => {
            schedule.environments = Some(listed.iter().map(|e| (*e).to_owned()).collect());
        }
        None => {}
    }
}

/// A job's `environments` must name at least one environment, each one the definition lists.
fn check_job_environments(job: &str, listed: Option<&[&str]>, known: &[String], problems: &mut Problems) {
    let Some(listed) = listed else { return };
    if listed.is_empty() {
        problems.add(
            job,
            "its environments list is empty, so the job exists nowhere: name environments or remove the option",
        );
    }
    for unknown in listed.iter().filter(|e| !known.iter().any(|known| known == *e)) {
        problems.add(job, format!("environment '{unknown}' is not one the definition lists"));
    }
}

/// How a job becomes dated, for the problems that need one.
const DATED_HOW: &str = "give its function a `date: ForDate` parameter";

/// Why a rule must be a named function: its name is shown wherever its effect is.
pub(crate) const NAMED_RULE: &str = "write it as a named function, so check, the calendar and the console can name it";
