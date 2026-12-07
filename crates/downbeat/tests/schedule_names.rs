//! How schedules are named: one schedule per input value (`.for_each_input`), and other times in
//! another deployment as a schedule the definition adds only there, as the test kit sees each
//! deployment's definition and as `check` refuses their misuse.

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

fn definition(pipeline: fn(&mut Pipeline)) -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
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

/// The deployments a product's definition is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deployment {
    Production,
    Staging,
}

/// Every five minutes in production, every fifteen elsewhere: the pipeline captures the
/// deployment and adds the schedule that fits it, named apart so the two never share a name.
fn definition_for(deployment: Deployment) -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
    definition.pipeline("all", move |pipeline| {
        the_rest(pipeline, &["sync_banners"]);
        let banners = pipeline.task(sync_banners);
        if deployment == Deployment::Production {
            banners.schedule(every(5.minutes()));
        } else {
            banners.schedule(every(15.minutes()).named("sync_banners_slow"));
        }
    });
    definition
}

fn times_of(schedules: &Schedules, schedule: &str) -> usize {
    schedules.on(schedule, monday()).unwrap().len()
}

#[test]
fn each_deployment_s_definition_has_only_its_own_schedule() {
    for deployment in [Deployment::Production, Deployment::Staging] {
        check(definition_for(deployment)).unwrap();
    }
    let production = Schedules::of(definition_for(Deployment::Production)).unwrap();
    assert_eq!(production.names(), ["sync_banners"]);
    assert_eq!(times_of(&production, "sync_banners"), 288);
    assert_eq!(production.on("sync_banners_slow", monday()), Err(ScheduleLookup::Unknown("sync_banners_slow".into())));

    let staging = Schedules::of(definition_for(Deployment::Staging)).unwrap();
    assert_eq!(staging.names(), ["sync_banners_slow"]);
    assert_eq!(times_of(&staging, "sync_banners_slow"), 96);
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
    let schedules = Schedules::of(definition(per_broker)).unwrap();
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
