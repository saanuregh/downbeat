//! How schedules are named: one schedule per input value (`.for_each_input`), and other times in
//! other environments as a second schedule with its own name, as the test kit sees them in each
//! environment and as `check` refuses their misuse.

use std::fmt;

use downbeat::prelude::*;
use downbeat::testing::{ScheduleLookup, Schedules, check};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TaskData)]
enum Broker {
    North,
    South,
    East,
}

impl fmt::Display for Broker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct Market {
    exchange: String,
    segment: String,
}

impl fmt::Display for Market {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.exchange, self.segment)
    }
}

fn market(exchange: &str, segment: &str) -> Market {
    Market { exchange: exchange.into(), segment: segment.into() }
}

#[task]
async fn sync_banners(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn expire_tokens(_run: Run, broker: Broker) -> TaskResult<()> {
    let _ = broker;
    Ok(())
}

#[task]
async fn intraday(_run: Run, market: Market) -> TaskResult<()> {
    let _ = market;
    Ok(())
}

const ENVIRONMENTS: [&str; 4] = ["production", "uat1", "uat2", "staging"];

fn definition(pipeline: fn(&mut Pipeline)) -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition.environments(ENVIRONMENTS);
    definition.pipeline("all", pipeline);
    definition
}

/// Every task but those named, so a definition has no "no pipeline names this task" problem.
fn the_rest(pipeline: &mut Pipeline, named: &[&str]) {
    let named = |task: &str| named.contains(&task);
    if !named("sync_banners") {
        pipeline.task(sync_banners);
    }
    if !named("expire_tokens") {
        pipeline.task(expire_tokens);
    }
    if !named("intraday") {
        pipeline.task(intraday);
    }
}

fn monday() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 23).unwrap()
}

fn times_in(pipeline: fn(&mut Pipeline), environment: &str, schedule: &str) -> Vec<String> {
    let schedules = Schedules::of(definition(pipeline), Some(environment)).unwrap();
    let occurrences = schedules.on(schedule, monday()).unwrap();
    occurrences.iter().map(|occurrence| occurrence.local().format("%H:%M").to_string()).collect()
}

/// Every five minutes in production, every fifteen elsewhere: two schedules named apart, on
/// environment lists that do not overlap.
fn slower_outside_production(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["sync_banners"]);
    pipeline
        .task(sync_banners)
        .schedule(every(5.minutes()).in_environments(["production"]))
        .schedule(every(15.minutes()).named("sync_banners_slow").in_environments(["uat1", "uat2", "staging"]));
}

#[test]
fn schedules_named_apart_on_other_environments_each_fire_only_in_their_own() {
    assert_eq!(problems(slower_outside_production), Vec::<String>::new());
    let everywhere = Schedules::of(definition(slower_outside_production), None).unwrap();
    assert_eq!(everywhere.names(), ["sync_banners", "sync_banners_slow"], "both register");

    let production = Schedules::of(definition(slower_outside_production), Some("production")).unwrap();
    assert_eq!(production.names(), ["sync_banners"]);
    assert_eq!(times_in(slower_outside_production, "production", "sync_banners").len(), 288);
    assert!(matches!(production.on("sync_banners_slow", monday()), Err(ScheduleLookup::NotInEnvironment { .. })));

    for environment in ["uat1", "uat2", "staging"] {
        let elsewhere = Schedules::of(definition(slower_outside_production), Some(environment)).unwrap();
        assert_eq!(elsewhere.names(), ["sync_banners_slow"], "in {environment}");
        assert_eq!(times_in(slower_outside_production, environment, "sync_banners_slow").len(), 96);
        assert!(matches!(elsewhere.on("sync_banners", monday()), Err(ScheduleLookup::NotInEnvironment { .. })));
    }
}

fn per_broker(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens", "intraday"]);
    pipeline.task(expire_tokens).schedules(daily_at(["04:19"]).for_each_input([
        Broker::North,
        Broker::South,
        Broker::East,
    ]));
    pipeline.task(intraday).schedules(
        daily_at(["21:45"])
            .named("intraday_timeseries")
            .for_each_input([market("NSE", "Equity"), market("NSE", "F&O")]),
    );
}

#[test]
fn for_each_input_makes_one_schedule_per_value_named_after_it() {
    let schedules = Schedules::of(definition(per_broker), Some("production")).unwrap();
    assert_eq!(
        schedules.names(),
        [
            "expire_tokens_east",
            "expire_tokens_north",
            "expire_tokens_south",
            "intraday_timeseries_nse_equity",
            "intraday_timeseries_nse_f_o",
        ]
    );
    let inputs: Vec<_> =
        schedules.day(monday()).unwrap().into_iter().map(|firing| (firing.schedule, firing.input)).collect();
    assert_eq!(
        inputs,
        [
            ("expire_tokens_east".to_owned(), json!("East")),
            ("expire_tokens_north".to_owned(), json!("North")),
            ("expire_tokens_south".to_owned(), json!("South")),
            ("intraday_timeseries_nse_equity".to_owned(), json!({ "exchange": "NSE", "segment": "Equity" })),
            ("intraday_timeseries_nse_f_o".to_owned(), json!({ "exchange": "NSE", "segment": "F&O" })),
        ]
    );
}

fn problems(pipeline: fn(&mut Pipeline)) -> Vec<String> {
    check(definition(pipeline)).map_or_else(|problems| problems.lines().to_vec(), |_| Vec::new())
}

fn assert_reported(problems: &[String], expected: &str) {
    assert!(problems.iter().any(|problem| problem == expected), "missing {expected:?} in {problems:#?}");
}

fn misuses(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens", "intraday"]);
    pipeline.task(expire_tokens).schedules(daily_at(["04:19"]).for_each_input([Broker::North, Broker::North]));
    pipeline.task(intraday).schedules(daily_at(["21:45"]).for_each_input([market("", "")]));
}

#[test]
fn check_refuses_each_misuse_of_for_each_input() {
    let problems = problems(misuses);
    for expected in [
        "expire_tokens_north: for_each_input gave two inputs this name; each input's text must differ",
        "intraday: for_each_input gave an input with no letters or digits to name its schedule by; give its type a Display that has some",
    ] {
        assert_reported(&problems, expected);
    }
}

#[test]
fn a_sound_definition_with_inputs_has_no_problems() {
    assert_eq!(problems(per_broker), Vec::<String>::new());
}
