//! Turning a schedule as written into one ready to fire: its name, its times checked, and with
//! `.varies_in(…)` the variant of the environment the registry is built for.

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::TimeDelta;
use chrono_tz::Tz;

use super::times::parse_time;
use super::{CompiledSchedule, DayRule, ScheduleForm, ScheduleSpec, Times, Varied};
use crate::registry::{NAMED_RULE, Problems, parse_zone};

/// The schedule's name: its own or the job's, ending with the input's text from
/// `.for_each_input(…)`.
pub(crate) fn name_of(spec: &ScheduleSpec, job: &str, problems: &mut Problems) -> String {
    let name = spec.name.clone().unwrap_or_else(|| job.to_owned());
    match spec.name_suffix.as_deref() {
        None => name,
        Some("") => {
            problems.add(
                &name,
                "for_each_input gave an input with no letters or digits to name its schedule by; give its type a Display that has some",
            );
            name
        }
        Some(suffix) => format!("{name}_{suffix}"),
    }
}

/// The problems of a schedule's variants that need the definition's environments: each must name
/// environments the schedule exists in, and no environment twice.
pub(crate) fn check_variants(name: &str, spec: &ScheduleSpec, known: &[String], problems: &mut Problems) {
    let mut named = BTreeSet::new();
    for variant in &spec.variants {
        if variant.environments.is_empty() {
            problems.add(name, "a variant names no environment; name one or remove it");
        }
        for environment in &variant.environments {
            if !named.insert(environment) {
                problems.add(name, format!("two variants name {environment}; give each environment one"));
            }
            match &spec.environments {
                Some(own) if !own.contains(environment) => problems.add(
                    name,
                    format!(
                        "it varies in {environment}, where it does not exist: add {environment} to its .in_environments(…) or remove the variant"
                    ),
                ),
                _ if !known.contains(environment) => {
                    problems.add(name, format!("environment '{environment}' is not one the definition lists"));
                }
                _ => {}
            }
        }
        for what in &variant.refused_changes {
            problems.add(
                name,
                format!("a variant changes its {what}; a variant changes only when the schedule fires, so change that on the schedule itself"),
            );
        }
        if !variant.spec.variants.is_empty() {
            problems.add(
                name,
                "a variant has variants of its own; a variant changes only when the schedule fires, so change that on the schedule itself",
            );
        }
    }
}

/// The schedule as it fires in `environment`: the variant that names it, else the schedule as
/// written. `None` for every environment (`check`) is the schedule as written. Every variant is
/// checked whichever is picked, so each environment's build reports the same problems.
pub(crate) fn compile(
    name: &str,
    job: &'static str,
    mut spec: ScheduleSpec,
    zone: Tz,
    environment: Option<&str>,
    problems: &mut Problems,
) -> Option<CompiledSchedule> {
    let variants = std::mem::take(&mut spec.variants);
    if variants.is_empty() {
        return compile_one(name, job, spec, zone, problems);
    }
    let mut compiled_variants = Vec::new();
    for variant in variants {
        // The variant's times, with everything else the schedule's own.
        let times = ScheduleSpec {
            name: spec.name.clone(),
            input: spec.input.clone(),
            environments: spec.environments.clone(),
            for_previous_date: spec.for_previous_date,
            variants: Vec::new(),
            name_suffix: spec.name_suffix.clone(),
            ..variant.spec
        };
        let subject = format!("{name} in {}", variant.environments.join(", "));
        compiled_variants.push((variant.environments, compile_one(&subject, job, times, zone, problems)));
    }
    let base = compile_one(name, job, spec, zone, problems)?;
    let mut variants = Vec::new();
    for (environments, compiled) in compiled_variants {
        let mut compiled = compiled?;
        name.clone_into(&mut compiled.name);
        variants.push((environments, compiled));
    }
    let picked = environment
        .and_then(|current| variants.iter().find(|(environments, _)| environments.iter().any(|e| e == current)))
        .map_or_else(|| base.clone(), |(_, variant)| variant.clone());
    Some(CompiledSchedule { varied: Some(Arc::new(Varied { base, variants })), ..picked })
}

/// The shortest `expire_after`: firing comes at least a poll after the occurrence, so a shorter
/// limit can drop every occurrence.
const SHORTEST_EXPIRY: std::time::Duration = std::time::Duration::from_mins(1);

fn compile_one(
    name: &str,
    job: &'static str,
    spec: ScheduleSpec,
    zone: Tz,
    problems: &mut Problems,
) -> Option<CompiledSchedule> {
    let zone = match &spec.zone {
        Some(own) => parse_zone(own, name, problems),
        None => zone,
    };
    let window = match &spec.window {
        Some((start, end)) => match (parse_time(start), parse_time(end)) {
            (Ok(start), Ok(end)) => Some((start, end)),
            (Err(error), _) | (_, Err(error)) => {
                problems.add(name, error);
                return None;
            }
        },
        None => None,
    };
    shift_and_stretch_problems(name, &spec, problems);
    let times = match spec.form {
        ScheduleForm::DailyAt(texts) => {
            if window.is_some() {
                problems.add(name, ".between(…) is for every(…); daily_at already lists its times");
            }
            if texts.is_empty() {
                problems.add(name, "daily_at needs at least one time");
            }
            let mut times = Vec::new();
            for text in texts {
                match parse_time(&text) {
                    Ok(time) => times.push(time),
                    Err(error) => problems.add(name, error),
                }
            }
            times.sort();
            Times::DailyAt(times)
        }
        ScheduleForm::Every(interval) => {
            let interval = interval.saturating_mul(spec.stretch.max(1));
            if interval.as_secs() < 1 {
                problems.add(name, "the shortest interval is one second");
            }
            // `every` counts from each local midnight, so a longer interval would fire once a day.
            if interval > std::time::Duration::from_hours(24) {
                problems.add(
                    name,
                    "the longest interval is one day; for a weekly or monthly job use daily_at(…) with \
                     .on_weekdays(…) or .on_days_of_month(…)",
                );
            }
            Times::Every { interval, window }
        }
    };
    if let Some(days) = &spec.month_days
        && days.iter().any(|day| !(1..=31).contains(day))
    {
        problems.add(name, "days of the month run from 1 to 31");
    }
    // As with an empty environment list, so a slip cannot silently turn a schedule off.
    if spec.weekdays.as_ref().is_some_and(Vec::is_empty) {
        problems.add(name, "its weekday list is empty, so it never fires: name weekdays or remove the schedule");
    }
    if spec.month_days.as_ref().is_some_and(Vec::is_empty) {
        problems
            .add(name, "its list of days of the month is empty, so it never fires: name days or remove the schedule");
    }
    if spec.expire_after.is_some_and(|limit| limit < SHORTEST_EXPIRY) {
        problems.add(
            name,
            "expire_after is under one minute, so an occurrence can expire before the scheduler fires it; give it a minute or more",
        );
    }
    if spec.day_rule.as_ref().is_some_and(DayRule::is_closure) {
        problems.add(name, format!("its day rule is a closure; {NAMED_RULE}"));
    }
    Some(CompiledSchedule {
        name: name.to_owned(),
        job,
        times,
        zone,
        weekdays: spec.weekdays,
        month_days: spec.month_days,
        day_rule: spec.day_rule,
        input: spec.input,
        environments: spec.environments,
        expire_after: spec.expire_after,
        for_previous_date: spec.for_previous_date,
        shift: TimeDelta::from_std(spec.shift).unwrap_or(TimeDelta::MAX),
        varied: None,
    })
}

/// `.shifted(…)` is for `daily_at` and `.stretched(…)` for `every`, each within its limits.
fn shift_and_stretch_problems(name: &str, spec: &ScheduleSpec, problems: &mut Problems) {
    match spec.form {
        ScheduleForm::DailyAt(_) if spec.stretch != 1 => problems.add(
            name,
            ".stretched(…) multiplies an every(…) interval; daily_at lists its times, so give the variant its own times",
        ),
        ScheduleForm::Every(_) if !spec.shift.is_zero() => problems.add(
            name,
            ".shifted(…) moves daily_at times; every(…) counts from midnight or from .between(…), so move its window instead",
        ),
        _ => {}
    }
    if spec.stretch == 0 {
        problems.add(name, ".stretched(0) leaves no interval; give a factor of 1 or more");
    }
    if spec.shift >= std::time::Duration::from_hours(24) {
        problems
            .add(name, ".shifted(…) moves times by less than a day; for another day use .on_weekdays(…) or a day rule");
    }
}
