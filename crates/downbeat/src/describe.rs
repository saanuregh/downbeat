//! Jobs and schedules in words: what `check` prints, what the schedule snapshot holds, and what the
//! API returns as "what starts it, its conditions and policies in plain words".

use std::fmt::Write as _;

use crate::pipeline::{LinkKind, NeedTest, WhenUnmet};
use crate::registry::{RegisteredJob, Registry};
use crate::schedule::{CompiledSchedule, Times};
use crate::units::format_duration;
use chrono::{NaiveTime, TimeDelta};

/// A schedule's times in words: `Asia/Kolkata every 30m from 18:45 to 22:30 on Mon, Tue`. A
/// schedule with variants is written as it is outside them, then each variant's times and what
/// else it changes: `Asia/Kolkata daily at 07:33 (uat1: daily at 07:34; uat2: daily at 07:35)`.
pub(crate) fn schedule(schedule: &CompiledSchedule) -> String {
    let Some(varied) = &schedule.varied else { return written(schedule) };
    let base = Parts::of(&varied.base);
    let variants: Vec<String> = varied
        .variants
        .iter()
        .map(|(environments, variant)| {
            let parts = Parts::of(variant);
            let zone = if variant.zone == varied.base.zone { String::new() } else { format!("{} ", variant.zone) };
            let differing: String =
                parts.filters().zip(base.filters()).filter(|(own, base)| own != base).map(|(own, _)| own).collect();
            format!("{}: {zone}{}{differing}", environments.join(", "), parts.times)
        })
        .collect();
    format!("{} ({})", written(&varied.base), variants.join("; "))
}

fn written(schedule: &CompiledSchedule) -> String {
    let parts = Parts::of(schedule);
    let mut text = format!("{} {}", schedule.zone, parts.times);
    text.extend(parts.filters());
    if let Some(environments) = &schedule.environments {
        write!(text, ", in {}", environments.join(", ")).ok();
    }
    text
}

/// The pieces of a schedule's description that a variant can change, each with its leading
/// separator, empty when the schedule has none.
struct Parts {
    times: String,
    weekdays: String,
    month_days: String,
    day_rule: String,
    expiry: String,
}

impl Parts {
    fn of(schedule: &CompiledSchedule) -> Parts {
        let times = match &schedule.times {
            Times::DailyAt(times) => {
                let times: Vec<String> = times.iter().map(|time| daily_time(*time, schedule.shift)).collect();
                format!("daily at {}", times.join(", "))
            }
            Times::Every { interval, window: None } => format!("every {}", format_duration(*interval)),
            Times::Every { interval, window: Some((start, end)) } => format!(
                "every {} from {} to {}",
                format_duration(*interval),
                start.format("%H:%M"),
                end.format("%H:%M")
            ),
        };
        let list = |values: &Option<Vec<String>>, before: &str, after: &str| {
            values.as_ref().map_or_default(|values| format!("{before}{}{after}", values.join(", ")))
        };
        Parts {
            times,
            weekdays: list(
                &schedule.weekdays.as_ref().map(|days| days.iter().map(ToString::to_string).collect()),
                " on ",
                "",
            ),
            month_days: list(
                &schedule.month_days.as_ref().map(|days| days.iter().map(ToString::to_string).collect()),
                " on day ",
                " of the month",
            ),
            day_rule: schedule.day_rule.as_ref().map_or_default(|rule| format!(", day rule {}", rule.name)),
            expiry: schedule
                .expire_after
                .map_or_default(|expire| format!(", expires after {}", format_duration(expire))),
        }
    }

    /// Everything after the times, in the order written.
    fn filters(&self) -> impl Iterator<Item = &str> {
        [&self.weekdays, &self.month_days, &self.day_rule, &self.expiry].into_iter().map(String::as_str)
    }
}

/// A daily time moved by `.shifted(…)`; one moved past midnight says so.
fn daily_time(time: NaiveTime, shift: TimeDelta) -> String {
    let (moved, wrapped) = time.overflowing_add_signed(shift);
    let next_day = if wrapped == 0 { "" } else { " the next day" };
    format!("{}{next_day}", moved.format("%H:%M"))
}

/// What starts a job and on what conditions, one phrase each.
pub(crate) fn triggers_and_conditions(registry: &Registry, job: &RegisteredJob) -> Vec<String> {
    let mut lines = Vec::new();
    for name in &job.schedules {
        if let Some(compiled) = registry.schedules.get(name) {
            let label = if name == job.spec.name { String::new() } else { format!(" ({name})") };
            let previous = if compiled.for_previous_date { ", for the previous date" } else { "" };
            let after = if compiled.only_after_job_dates { ", only after the job's dates" } else { "" };
            lines.push(format!("schedule{label}: {}{previous}{after}", schedule(compiled)));
        }
    }
    if let Some(link) = &job.link {
        let parents = link.parents.join(" and ");
        let adapted = if link.mapped { ", adapted" } else { "" };
        lines.push(match link.kind {
            LinkKind::After => format!("after {parents}{adapted}"),
            LinkKind::AfterEnded => format!("after {parents} ends in any way"),
        });
    }
    if job.spec.if_changed {
        lines.push("if its input changed".to_owned());
    }
    for need in &job.needs {
        let what = match need.test {
            NeedTest::DoneFor(_) => "for the input this run needs".to_owned(),
            NeedTest::DoneWithin(within) => format!("within {}", format_duration(within)),
            NeedTest::DoneOnSameDate => "for the same date".to_owned(),
        };
        let unmet = match need.when_unmet {
            WhenUnmet::Skip => "",
            WhenUnmet::Wait => ", or wait",
            WhenUnmet::Fail => ", or fail",
        };
        lines.push(format!("needs {} {what}{unmet}", need.job));
    }
    for condition in &job.conditions {
        lines.push(format!("only if '{}'", condition.name));
    }
    if lines.is_empty() {
        lines.push("started only by people and programs".to_owned());
    }
    // What dates it runs for is not a trigger, so it comes after.
    let latest_start = job.spec.not_after.as_ref().map_or_default(|rule| format!(", latest start by {}", rule.name));
    let ready = job.spec.not_before.as_ref().map_or_default(|rule| format!(", ready by {}", rule.name)) + &latest_start;
    if job.spec.dated {
        let from = job.dates_from.map_or_default(|parent| format!(" (from {parent})"));
        let dates =
            job.dates.as_ref().map_or_else(|| "every date".to_owned(), |rule| format!("dates by {}{from}", rule.name));
        let latest = if job.spec.latest_date_only { ", the latest only" } else { "" };
        lines.push(format!("for {dates}{latest}{ready}"));
    } else if let Some(rule) = &job.dates {
        lines.push(format!("on dates by {}{ready}", rule.name));
    } else if let Some(rule) = &job.spec.not_before {
        lines.push(format!("each date ready by {}{latest_start}", rule.name));
    } else if job.spec.not_after.is_some() {
        lines.push(format!("each date{latest_start}"));
    }
    if let Some(environments) = job.spec.environments {
        lines.push(format!("in {}", environments.join(", ")));
    }
    lines
}

/// Every pipeline with its jobs, sorted, as `check` prints it and the snapshot stores it.
pub(crate) fn snapshot(registry: &Registry) -> String {
    let mut text = String::new();
    for (pipeline, jobs) in &registry.pipelines {
        writeln!(text, "{pipeline}").ok();
        let mut jobs = jobs.clone();
        jobs.sort_unstable();
        for name in jobs {
            let Some(job) = registry.job(name) else { continue };
            let kind = if job.spec.is_program() { " (program)" } else { "" };
            writeln!(text, "  {name}{kind}").ok();
            for line in triggers_and_conditions(registry, job) {
                writeln!(text, "    {line}").ok();
            }
            for line in job.spec.policy.describe() {
                writeln!(text, "    {line}").ok();
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::times::parse_time;

    fn at_seven(environments: Option<Vec<String>>) -> CompiledSchedule {
        CompiledSchedule {
            name: "report".into(),
            job: "report",
            times: Times::DailyAt(vec![parse_time("07:00").unwrap()]),
            zone: chrono_tz::Asia::Kolkata,
            weekdays: None,
            month_days: None,
            day_rule: None,
            input: None,
            environments,
            expire_after: None,
            for_previous_date: false,
            only_after_job_dates: false,
            shift: TimeDelta::zero(),
            varied: None,
        }
    }

    #[test]
    fn a_schedule_names_the_environments_it_is_limited_to() {
        let limited = at_seven(Some(vec!["production".into(), "staging".into()]));
        assert_eq!(schedule(&limited), "Asia/Kolkata daily at 07:00, in production, staging");
        assert_eq!(schedule(&at_seven(None)), "Asia/Kolkata daily at 07:00");
    }

    /// The schedule as the registry compiles it in `environment`.
    fn compiled<K>(schedule: crate::Schedule<(), K>, environment: Option<&str>) -> CompiledSchedule {
        let mut problems = crate::registry::Problems::default();
        let compiled = crate::schedule::compile::compile(
            "token",
            "token",
            schedule.spec,
            chrono_tz::Asia::Kolkata,
            environment,
            &mut problems,
        );
        compiled.expect("a sound schedule")
    }

    #[test]
    fn a_schedule_with_variants_prints_each_variant_s_times_in_every_environment() {
        use crate::units::DurationExt;
        let staggered = || {
            crate::daily_at(["07:33"])
                .in_environments(["production", "uat1", "uat2"])
                .varies_in(["uat1"], |s| s.shifted(1.minutes()))
                .varies_in(["uat2"], |s| s.shifted(2.minutes()).expire_after(1.hours()))
        };
        let expected = "Asia/Kolkata daily at 07:33, in production, uat1, uat2 \
                        (uat1: daily at 07:34; uat2: daily at 07:35, expires after 1h)";
        for environment in [None, Some("production"), Some("uat1")] {
            assert_eq!(schedule(&compiled(staggered(), environment)), expected, "in {environment:?}");
        }
        let stretched = crate::every(5.minutes())
            .day_rule(trading_days)
            .varies_in(["staging", "staging4"], |s| s.stretched(3).in_zone("UTC"));
        assert_eq!(
            schedule(&compiled(stretched, None)),
            "Asia/Kolkata every 5m, day rule trading_days (staging, staging4: UTC every 15m)"
        );
        let late = crate::daily_at(["23:50"]).varies_in(["uat1"], |s| s.shifted(30.minutes()));
        assert_eq!(schedule(&compiled(late, None)), "Asia/Kolkata daily at 23:50 (uat1: daily at 00:20 the next day)");
    }

    struct Calendar;

    fn trading_days(_date: chrono::NaiveDate, _calendar: &Calendar) -> crate::Day {
        crate::Day::Normal
    }
}
