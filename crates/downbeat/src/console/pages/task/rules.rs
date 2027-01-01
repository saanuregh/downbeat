//! What starts a task and what limits it, as sentences for its page, each rule once. `check`, `--help` and the API
//! have their own, shorter words for the same settings (`describe.rs`).

use std::time::Duration;

use maud::{Html, html};

use crate::console::components::sentence;
use crate::describe;
use crate::pipeline::{FactSpec, FactTest};
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, DatePicker, OnRule, ScheduleWindow, SpecialTimes, Times};
use crate::task::{Failure, Limits, Queue, TaskSpec};
use crate::units::format_duration;

/// One rule, in a sentence or a few that belong together.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Rule {
    says: String,
    /// Its `data-test` hook.
    test: Option<&'static str>,
}

impl Rule {
    fn new(says: impl Into<String>) -> Rule {
        Rule { says: says.into(), test: None }
    }

    fn named(test: &'static str, says: impl Into<String>) -> Rule {
        Rule { test: Some(test), ..Rule::new(says) }
    }
}

pub(super) fn list(rules: &[Rule]) -> Html {
    html! { ul.lines { @for rule in rules { li data-test=[rule.test] { (rule.says) } } } }
}

/// What starts the task, and on what conditions.
pub(super) fn starts(registry: &Registry, task: &RegisteredTask) -> Vec<Rule> {
    let spec = &task.spec;
    let mut rules: Vec<Rule> = Vec::new();
    for found in task.schedules.iter().filter_map(|name| registry.schedules.get(name)) {
        let rule = Rule::new(schedule(found, &spec.limits));
        // Two schedules may differ in their input alone, which the page's table of schedules shows.
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    for (nth, link) in task.links.iter().enumerate() {
        let or = if nth == 0 { "" } else { "or " };
        rules.push(Rule::new(sentence(&format!("{or}{}.", describe::link(link)))));
    }
    if rules.is_empty() {
        rules.push(Rule::new("Only a person or a program starts it."));
    }
    rules.extend(task.needs.iter().map(|need| Rule::new(format!("Only when {}.", is_done(need)))));
    rules.extend(task.waits.iter().map(|wait| Rule::new(format!("Waits until {}.", is_done(wait)))));
    if let Some(rule) = &spec.accepts {
        rules.push(Rule::new(format!("Only for an input that {} accepts.", rule.name)));
    }
    rules.extend(dates(spec).map(|says| Rule::named("dates", says)));
    let window = [
        ("Waits until", &spec.not_before),
        ("Must start by", &spec.start_by),
        ("Must finish by", &spec.finish_by),
        ("What it needs must be ready by", &spec.ready_by),
    ];
    for (words, function) in window {
        rules.extend(function.as_ref().map(|function| Rule::new(format!("{words} {}.", function.name))));
    }
    rules
}

/// "Every 5m, on weekdays. A run that has not started after 5m is dropped." The task's `limits` hold for its runs too.
fn schedule(schedule: &CompiledSchedule, limits: &Limits) -> String {
    // No `..`: a new setting does not compile until it is said here. The zone is that of every time of the console.
    let CompiledSchedule {
        name: _,
        task: _,
        times,
        zone: _,
        input: _,
        on,
        special_times,
        unless_already_done,
        date_picker,
        window,
    } = schedule;
    let mut says = vec![format!("{}.", when(times, on.as_ref(), special_times))];
    if *unless_already_done {
        says.push("Not again for a day that is done.".to_owned());
    }
    says.extend(date_picker.map(|picker| {
        let of = match picker {
            DatePicker::PreviousDate => "before",
            DatePicker::LatestDate => "up to",
        };
        format!("Each run is for the task's latest date {of} that day.")
    }));
    let ScheduleWindow { start_by, finish_by, start_within, expire_quietly } = window;
    says.extend(start_by.as_ref().map(|function| format!("It must start by {}.", function.name)));
    says.extend(finish_by.as_ref().map(|function| format!("It must finish by {}.", function.name)));
    let within = start_within.map(|within| within.min(limits.start_within));
    says.extend(too_late(within, *expire_quietly || limits.expire_quietly));
    says.join(" ")
}

/// The times of a schedule alone: "Every 5m, on weekdays".
pub(super) fn times(schedule: &CompiledSchedule) -> String {
    when(&schedule.times, schedule.on.as_ref(), &schedule.special_times)
}

fn when(times: &Times, on: Option<&OnRule>, instead: &[SpecialTimes]) -> String {
    let at = match times {
        Times::DailyAt(times) => format!("At {}", describe::clock_times(times)),
        Times::Every { interval } => format!("Every {}", format_duration(*interval)),
    };
    let on = on.map_or_default(|rule| format!(", on {}", rule.name));
    let instead = instead
        .iter()
        .map(|special| format!(", on {} at {} instead", special.rule.name, describe::clock_times(&special.times)));
    format!("{at}{on}{}", instead.collect::<String>())
}

/// What becomes of a run that did not start in time: dropped, when that is routine, or expired, which leaves its day
/// not done.
fn too_late(within: Option<Duration>, quietly: bool) -> Option<String> {
    let within = within.map(format_duration);
    match (within, quietly) {
        (Some(within), true) => Some(format!("A run that has not started after {within} is dropped.")),
        (Some(within), false) => Some(format!("A run that has not started after {within} expires.")),
        (None, true) => Some("A run that would start too late is dropped.".to_owned()),
        (None, false) => None,
    }
}

fn is_done(fact: &FactSpec) -> String {
    match fact.test {
        FactTest::DoneWithin(within) => format!("{} succeeded in the last {}", fact.task, format_duration(within)),
        FactTest::DoneOnSameDate => format!("{} is done for the same day", fact.task),
    }
}

/// Which dates it has, and what it does with them.
fn dates(spec: &TaskSpec) -> Option<String> {
    let says = [
        spec.dates.as_ref().map(|rule| format!("Only for dates in {}.", rule.name)),
        spec.latest_date_only.then(|| "A date older than one that is done is passed over.".to_owned()),
        spec.reads_date.then(|| "It reads the date each run is for.".to_owned()),
    ];
    let says: Vec<String> = says.into_iter().flatten().collect();
    (!says.is_empty()).then(|| says.join(" "))
}

/// How long and how often the task tries, and every other limit that differs from the usual.
pub(super) fn limits(task: &RegisteredTask) -> Vec<Rule> {
    let limits = &task.spec.limits;
    // No `..`: a new limit does not compile until it is said here.
    let Limits {
        queue,
        priority,
        timeout: _,
        time_to_stop,
        retries: _,
        retry_after: _,
        retry_on: _,
        if_not_ready_wait,
        if_not_ready_wait_for_next_scheduled_time,
        start_within,
        expire_quietly,
        turn: _,
        keep_runs_for,
        keep_chains_at_most,
        expect_success_every,
    } = limits;
    let usual = &Limits::DEFAULT;
    let mut rules = vec![Rule::new(tries(limits))];
    let mut add = |says: Option<String>| rules.extend(says.map(Rule::new));
    add(time_to_stop.map(|time| format!("It has {} to stop once asked.", format_duration(time))));
    let wait = format_duration(*if_not_ready_wait);
    add(if *if_not_ready_wait_for_next_scheduled_time {
        Some(format!("When it is not ready it waits for its next scheduled time, or {wait} without one."))
    } else {
        (*if_not_ready_wait != usual.if_not_ready_wait)
            .then(|| format!("When it is not ready it is tried again after {wait}."))
    });
    add((start_within != &usual.start_within || *expire_quietly)
        .then(|| too_late(Some(*start_within), *expire_quietly))
        .flatten());
    add(limits.one_at_a_time_per().map(|field| format!("One run at a time for each {field}.")));
    add(expect_success_every.map(|every| format!("It should succeed every {}.", format_duration(every))));
    add((keep_runs_for != &usual.keep_runs_for)
        .then(|| format!("Its runs are kept for {}.", format_duration(*keep_runs_for))));
    add(keep_chains_at_most.map(|count| match count {
        1 => "Only its newest chain is kept, besides failed ones.".to_owned(),
        count => format!("Only its newest {count} chains are kept, besides failed ones."),
    }));
    add((*priority != usual.priority)
        .then(|| format!("Priority {priority} in its queue, where the highest goes first.")));
    add(task.spec.supports_dry_run.then(|| "It can do a dry run.".to_owned()));
    if *queue != Queue::DEFAULT {
        rules.push(Rule::named("queue", format!("Runs on queue {queue}.")));
    }
    let areas: Vec<&str> = task.areas.iter().map(|area| area.name()).collect();
    if !areas.is_empty() {
        let label = if areas.len() == 1 { "Access area" } else { "Access areas" };
        rules.push(Rule::named("access-areas", format!("{label}: {}.", areas.join(", "))));
    }
    rules
}

/// "Up to 3 tries of 5m each, 10s to 20s apart: 15m30s in all."
fn tries(limits: &Limits) -> String {
    let Some(apart) = limits.tries_apart() else {
        return match limits.time_limit() {
            Some(limit) => format!("One try of at most {}.", format_duration(limit)),
            None => "One try, without a time limit.".to_owned(),
        };
    };
    let tries = limits.tries();
    let says = match limits.time_limit().zip(limits.most_work()) {
        Some((limit, total)) => {
            let (limit, total) = (format_duration(limit), format_duration(total));
            format!("Up to {tries} tries of {limit} each, {apart} apart: {total} in all.")
        }
        None => format!("Up to {tries} tries without a time limit, {apart} apart."),
    };
    let kinds: Vec<&str> = limits
        .retry_on()
        .into_iter()
        .map(|kind| match kind {
            Failure::Error => "an error",
            Failure::Timeout => "a timeout",
            Failure::Crash => "a crash",
        })
        .collect();
    // After any of the three it goes without saying.
    if kinds.len() == 3 { says } else { format!("{says} Only after {}.", kinds.join(" or ")) }
}

#[cfg(test)]
mod tests {
    use jiff::civil::Date;

    use super::*;
    use crate::access::AccessArea;
    use crate::{Definition, DurationExt as _, TaskFacts as _, daily_at, every, time};

    stub_tasks! { prices: () => (), archive: () => (), report: () => (), plain: () => () }

    fn weekdays(date: Date) -> bool {
        date.weekday().to_monday_one_offset() <= 5
    }

    fn half_days(date: Date) -> bool {
        date.day() == 24
    }

    fn registry() -> Registry {
        let definition = Definition::new("UTC").pipeline("market", |p| {
            p.access_area(AccessArea::named("payments"));
            p.task(prices)
                .schedule(every(5.minutes()).on(weekdays))
                .queue(Queue::named("heavy"))
                .retries(2)
                .retry_after(10.seconds()..=20.seconds())
                .retry_on([Failure::Timeout, Failure::Crash])
                .keep_chains_at_most(50);
            p.task(archive)
                .schedule([
                    daily_at([time!("07:00"), time!("17:30")])
                        .instead_on(half_days, time!("13:00"))
                        .start_within(6.hours()),
                    daily_at([time!("07:00"), time!("17:30")])
                        .instead_on(half_days, time!("13:00"))
                        .start_within(6.hours())
                        .label("again"),
                ])
                .dates(weekdays)
                .latest_date_only()
                .timeout(Duration::MAX)
                .expect_success_every(2.days());
            p.task(report)
                .after(prices)
                .schedule(daily_at(time!("09:00")).start_within(6.hours()))
                .needs(archive.done_within(1.hours()))
                .start_within(1.hours())
                .expire_quietly();
            p.task(plain);
        });
        Registry::build(definition).unwrap()
    }

    fn said(rules: Vec<Rule>) -> Vec<String> {
        rules.into_iter().map(|rule| rule.says).collect()
    }

    #[test]
    fn what_starts_a_task_is_said_once_in_sentences() {
        let registry = registry();
        let of = |name: &str| said(starts(&registry, registry.task(name).unwrap()));
        assert_eq!(of("prices"), ["Every 5m, on weekdays. A run that has not started after 5m is dropped."]);
        assert_eq!(
            of("archive"),
            [
                "At 07:00, 17:30, on half_days at 13:00 instead. A run that has not started after 6h expires.",
                "Only for dates in weekdays. A date older than one that is done is passed over.",
            ],
            "two schedules with the same words are one line"
        );
        assert_eq!(
            of("report"),
            [
                "At 09:00. A run that has not started after 1h is dropped.",
                "After prices.",
                "Only when archive succeeded in the last 1h.",
            ],
            "the shorter of the schedule's 6h and the task's 1h"
        );
        assert_eq!(of("plain"), ["Only a person or a program starts it."]);
    }

    #[test]
    fn limits_say_the_tries_and_then_only_what_is_unusual() {
        let registry = registry();
        let of = |name: &str| said(limits(registry.task(name).unwrap()));
        // The stub tasks can all do a dry run.
        let (area, dry) = ("Access area: payments.", "It can do a dry run.");
        assert_eq!(
            of("prices"),
            [
                "Up to 3 tries of 5m each, 10s to 20s apart: 15m30s in all. Only after a timeout or a crash.",
                "Only its newest 50 chains are kept, besides failed ones.",
                dry,
                "Runs on queue heavy.",
                area,
            ]
        );
        assert_eq!(of("archive"), ["One try, without a time limit.", "It should succeed every 2d.", dry, area]);
        let dropped = "A run that has not started after 1h is dropped.";
        assert_eq!(of("report"), ["One try of at most 5m.", dropped, dry, area]);
        assert_eq!(of("plain"), ["One try of at most 5m.", dry, area]);
    }
}
