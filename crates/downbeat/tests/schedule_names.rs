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
    let mut definition = Definition::new("Asia/Kolkata");
    definition = definition.pipeline("all", pipeline);
    definition
}

fn monday() -> Date {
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
    let mut definition = Definition::new("Asia/Kolkata");
    definition = definition.pipeline("all", move |pipeline| {
        let banners = pipeline.task(sync_banners);
        if deployment == Deployment::Production {
            banners.schedule(every(5.minutes()));
        } else {
            banners.schedule(every(15.minutes()).label("slow"));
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
    let mut tokens = pipeline.task(expire_tokens);
    for (broker, name) in [(Broker::North, "north"), (Broker::South, "south"), (Broker::East, "east")] {
        tokens = tokens.schedule(daily_at(time!("04:19")).with_input(broker).label(name));
    }
    pipeline.task(intraday).schedule(
        [(market("NSE", "Equity"), "nse_equity"), (market("NSE", "F&O"), "nse_f_o")]
            .map(|(market, name)| daily_at(time!("21:45")).with_input(market).label(format!("timeseries_{name}"))),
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
    pipeline.task(expire_tokens).schedule(
        [Broker::North, Broker::South].map(|broker| daily_at(time!("04:19")).with_input(broker).label("tokens")),
    );
    pipeline.task(intraday).schedule(
        [market("NSE", "Equity"), market("NSE", "F&O")].map(|market| daily_at(time!("21:45")).with_input(market)),
    );
}

#[test]
fn check_refuses_a_loop_that_names_two_schedules_alike() {
    let problems = problems(misuses);
    for expected in [
        "expire_tokens_tokens: two schedules have this name; give one of them another label",
        "intraday: a task's second schedule needs a label: add .label(\"…\")",
    ] {
        assert_reported(&problems, expected);
    }
}

#[test]
fn a_sound_definition_with_inputs_has_no_problems() {
    assert_eq!(problems(per_broker), Vec::<String>::new());
}

fn labelled(pipeline: &mut Pipeline) {
    pipeline.task(sync_banners).schedule(every(5.minutes()));
    pipeline.task(expire_tokens).schedule([
        daily_at(time!("04:19")).with_input(Broker::North).label("north"),
        daily_at(time!("04:19")).with_input(Broker::South).label("south"),
    ]);
}

#[test]
fn a_label_names_a_schedule_after_its_task() {
    let schedules = Schedules::of(definition(labelled)).unwrap();
    assert_eq!(schedules.names(), ["expire_tokens_north", "expire_tokens_south", "sync_banners"]);
}

#[test]
fn a_task_with_one_schedule_needs_no_label() {
    assert_eq!(problems(labelled), Vec::<String>::new());
    let schedules = Schedules::of(definition(labelled)).unwrap();
    assert_eq!(times_of(&schedules, "sync_banners"), 288);
}

fn labelled_twice(pipeline: &mut Pipeline) {
    pipeline.task(expire_tokens).schedule(daily_at(time!("04:19")).with_input(Broker::North).label("north").label("n"));
}

#[test]
fn a_label_given_twice_is_refused() {
    assert_reported(
        &problems(labelled_twice),
        "expire_tokens_n: .label is given twice, and the second would replace the first; keep one",
    );
}

fn one_label_twice(pipeline: &mut Pipeline) {
    pipeline.task(expire_tokens).schedule(
        [Broker::North, Broker::South].map(|broker| daily_at(time!("04:19")).with_input(broker).label("tokens")),
    );
}

#[test]
fn two_schedules_with_one_label_are_refused() {
    assert_reported(
        &problems(one_label_twice),
        "expire_tokens_tokens: two schedules have this name; give one of them another label",
    );
}
