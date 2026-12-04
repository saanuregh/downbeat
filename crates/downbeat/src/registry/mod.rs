//! The registry: a definition with its pipelines run and everything checked, as every engine
//! process uses it. Building it is what `check` does; a role refuses to start if it finds problems.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono_tz::Tz;

use crate::definition::{Definition, Migrations, OnEvent, Redact, Settings};
use crate::dependencies::Dependencies;
use crate::job::{JobSpec, Policy, ProgramEnv};
use crate::pipeline::{Condition, Entry, LinkSpec, NeedSpec, Pipeline};
use crate::schedule::compile;
use crate::schedule::{CompiledSchedule, DayRule, NotBeforeRule};

mod checks;
mod dates;

use checks::{check_dependencies, check_graph};

/// A job with everything the pipelines say about it.
pub(crate) struct RegisteredJob {
    pub(crate) spec: JobSpec,
    pub(crate) pipeline: String,
    pub(crate) link: Option<LinkSpec>,
    pub(crate) if_changed: bool,
    pub(crate) needs: Vec<NeedSpec>,
    pub(crate) conditions: Vec<Condition>,
    /// The names of its schedules in this environment.
    pub(crate) schedules: Vec<String>,
    /// Which dates the job has: its `.dates(…)`, or for a dated follower the rule it takes from
    /// `dates_from`; every date without either.
    pub(crate) dates: Option<DayRule>,
    /// The parent whose rule `dates` is, for a dated follower without a `.dates` of its own.
    pub(crate) dates_from: Option<&'static str>,
    /// `.not_before(…)`: when a date's run may start; at any time without it.
    pub(crate) not_before: Option<NotBeforeRule>,
    /// A `.needs` was written before an `.only_if`, which is tested first: `check` warns.
    pub(crate) needs_before_only_if: bool,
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
        check_dependencies(&jobs, &schedules, &definition.dependencies, &mut problems);
        if let Some(problem) = definition.settings.shutdown_problem() {
            problems.add("settings", problem);
        }
        for problem in definition.settings.timing_problems() {
            problems.add("settings", problem);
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
        problems.add(subject, "no zone is set; call .zone(\"Area/City\") (there is no implicit UTC)");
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
    if entry.if_changed && !entry.job.takes_input {
        problems.add(job_name, ".if_changed() needs a job that takes an input; with none, every run is the same");
    }
    let mut names = Vec::new();
    for (index, schedule) in entry.schedules.into_iter().enumerate() {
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
    if entry.dates.as_ref().is_some_and(DayRule::is_closure) {
        problems.add(job_name, format!("its dates rule is a closure; {NAMED_RULE}"));
    }
    if entry.not_before.as_ref().is_some_and(NotBeforeRule::is_closure) {
        problems.add(job_name, format!("its not_before rule is a closure; {NAMED_RULE}"));
    }
    // Only a second attempt waits a backoff or reads `retry_on`, so with one they do nothing.
    let policy = &entry.job.policy;
    if policy.attempts <= 1 {
        if policy.retry_on != Policy::DEFAULT.retry_on {
            problems.add(job_name, "retry_on has no effect with one attempt; set attempts to 2 or more");
        }
        if policy.backoff != Policy::DEFAULT.backoff {
            problems.add(job_name, "backoff has no effect with one attempt; set attempts to 2 or more");
        }
    }
    RegisteredJob {
        spec: entry.job,
        pipeline: pipeline.to_owned(),
        link: entry.link,
        if_changed: entry.if_changed,
        needs: entry.needs,
        conditions: entry.conditions,
        schedules: names,
        dates: entry.dates,
        dates_from: None,
        not_before: entry.not_before,
        needs_before_only_if: entry.needs_before_only_if,
    }
}

/// How a job becomes dated, for the problems that need one.
const DATED_HOW: &str = "give its function a `date: ForDate` parameter";

/// Why a day rule must be a named function: its name is shown wherever the day is.
pub(crate) const NAMED_RULE: &str = "write it as a named function, so check, the calendar and the console can name it";
