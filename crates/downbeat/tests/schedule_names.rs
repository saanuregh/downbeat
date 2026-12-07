//! How schedules are named: one schedule per input value, added in a loop and named after its
//! value, and other times in another deployment as a schedule the definition adds only there, as
//! the test kit sees each deployment's definition and as `check` refuses their misuse.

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct Market {
    exchange: String,
    segment: String,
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
    downbeat::date!("2026-11-23")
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
    let mut tokens = pipeline.task(expire_tokens);
    for (broker, name) in [(Broker::North, "north"), (Broker::South, "south"), (Broker::East, "east")] {
        tokens = tokens.schedule(daily_at([time!("04:19")]).input(broker).named(&format!("expire_tokens_{name}")));
    }
    pipeline.task(intraday).schedules(
        [(market("NSE", "Equity"), "nse_equity"), (market("NSE", "F&O"), "nse_f_o")].map(|(market, name)| {
            daily_at([time!("21:45")]).input(market).named(&format!("intraday_timeseries_{name}"))
        }),
    );
}

#[test]
fn a_loop_makes_one_schedule_per_value_each_named_after_it() {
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
    pipeline.task(expire_tokens).schedules(
        [Broker::North, Broker::South].map(|broker| daily_at([time!("04:19")]).input(broker).named("tokens")),
    );
    pipeline.task(intraday).schedules(
        [market("NSE", "Equity"), market("NSE", "F&O")].map(|market| daily_at([time!("21:45")]).input(market)),
    );
}

#[test]
fn check_refuses_a_loop_that_names_two_schedules_alike() {
    let problems = problems(misuses);
    for expected in
        ["tokens: two schedules have this name", "intraday: a task's second schedule needs a name: add .named(\"…\")"]
    {
        assert_reported(&problems, expected);
    }
}

#[test]
fn a_sound_definition_with_inputs_has_no_problems() {
    assert_eq!(problems(per_broker), Vec::<String>::new());
}
