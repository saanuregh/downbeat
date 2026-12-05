//! One schedule whose times vary by environment (`.varies_in`, with `.shifted` and `.stretched`),
//! and one schedule per input value (`.for_each_input`), as the test kit sees them in each
//! environment and as `check` refuses their misuse.

use std::fmt;

use chrono::NaiveTime;
use downbeat::prelude::*;
use downbeat::testing::{Schedules, check_problems};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JobData)]
enum Broker {
    Zerodha,
    AngelBroking,
    Icici,
}

impl fmt::Display for Broker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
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

#[job]
async fn token_refresh(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job]
async fn sync_banners(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job]
async fn expire_tokens(_run: Run, broker: Broker) -> JobResult<()> {
    let _ = broker;
    Ok(())
}

#[job]
async fn intraday(_run: Run, market: Market) -> JobResult<()> {
    let _ = market;
    Ok(())
}

#[job]
async fn previous_day(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

const ENVIRONMENTS: [&str; 4] = ["production", "uat1", "uat2", "staging"];

fn definition(pipeline: fn(&mut Pipeline)) -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition.environments(ENVIRONMENTS);
    definition.pipeline("all", pipeline);
    definition
}

/// Every job but those named, so a definition has no "no pipeline names this job" problem.
fn the_rest(pipeline: &mut Pipeline, named: &[&str]) {
    let named = |job: &str| named.contains(&job);
    if !named("token_refresh") {
        pipeline.job(token_refresh);
    }
    if !named("sync_banners") {
        pipeline.job(sync_banners);
    }
    if !named("expire_tokens") {
        pipeline.job(expire_tokens);
    }
    if !named("intraday") {
        pipeline.job(intraday);
    }
    if !named("previous_day") {
        pipeline.job(previous_day);
    }
}

fn monday() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 23).unwrap()
}

async fn times_in(pipeline: fn(&mut Pipeline), environment: &str, schedule: &str) -> Vec<String> {
    let schedules = Schedules::of(definition(pipeline), Some(environment)).unwrap();
    let occurrences = schedules.on(schedule, monday()).await.unwrap();
    occurrences.iter().map(|occurrence| occurrence.local().format("%H:%M").to_string()).collect()
}

fn staggered(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["token_refresh"]);
    pipeline.job(token_refresh).schedule(
        daily_at(["07:33", "08:01"])
            .varies_in(["uat1"], |s| s.shifted(1.minutes()))
            .varies_in(["uat2"], |s| s.shifted(2.minutes())),
    );
}

#[tokio::test]
async fn varies_in_shifts_the_times_only_in_the_environments_it_names() {
    assert_eq!(times_in(staggered, "production", "token_refresh").await, ["07:33", "08:01"]);
    assert_eq!(times_in(staggered, "uat1", "token_refresh").await, ["07:34", "08:02"]);
    assert_eq!(times_in(staggered, "uat2", "token_refresh").await, ["07:35", "08:03"]);
    assert_eq!(times_in(staggered, "staging", "token_refresh").await, ["07:33", "08:01"]);
    let every_schedule = Schedules::of(definition(staggered), None).unwrap();
    assert_eq!(every_schedule.names(), ["token_refresh"], "one schedule, one name, in every environment");
}

fn stretched(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["sync_banners"]);
    pipeline
        .job(sync_banners)
        .schedule(every(5.minutes()).between("09:00", "10:00").varies_in(["staging"], |s| s.stretched(3)));
}

#[tokio::test]
async fn stretched_multiplies_an_interval_in_the_environments_it_names() {
    assert_eq!(times_in(stretched, "production", "sync_banners").await.len(), 13);
    assert_eq!(times_in(stretched, "staging", "sync_banners").await, ["09:00", "09:15", "09:30", "09:45", "10:00"]);
}

fn shifted_past_midnight(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["previous_day"]);
    pipeline.job(previous_day).schedule(daily_at(["23:50"]).varies_in(["uat1"], |s| s.shifted(30.minutes())));
}

#[tokio::test]
async fn a_time_shifted_past_midnight_fires_the_next_day_for_the_date_it_was_shifted_from() {
    let schedules = Schedules::of(definition(shifted_past_midnight), Some("uat1")).unwrap();
    let occurrences = schedules.on("previous_day", monday()).await.unwrap();
    assert_eq!(occurrences.len(), 1);
    let tuesday = monday().succ_opt().unwrap();
    assert_eq!(occurrences[0].local(), tuesday.and_time(NaiveTime::from_hms_opt(0, 20, 0).unwrap()));
    assert_eq!(occurrences[0].date(), monday());
    assert_eq!(schedules.date_for("previous_day", &occurrences[0]).await.unwrap(), Some(monday()));
}

fn input_before(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens"]);
    pipeline
        .job(expire_tokens)
        .schedule(daily_at(["04:19"]).input(|_| Broker::Zerodha).varies_in(["uat1"], |s| s.shifted(15.minutes())));
}

fn input_after(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens"]);
    pipeline
        .job(expire_tokens)
        .schedule(daily_at(["04:19"]).varies_in(["uat1"], |s| s.shifted(15.minutes())).input(|_| Broker::Zerodha));
}

#[tokio::test]
async fn a_variant_keeps_the_input_given_before_or_after_it() {
    for pipeline in [input_before as fn(&mut Pipeline), input_after] {
        let schedules = Schedules::of(definition(pipeline), Some("uat1")).unwrap();
        let firings = schedules.day(monday()).await.unwrap();
        let seen: Vec<_> = firings
            .iter()
            .map(|firing| {
                (firing.schedule.as_str(), firing.occurrence.local().format("%H:%M").to_string(), &firing.input)
            })
            .collect();
        assert_eq!(seen, [("expire_tokens", "04:34".to_owned(), &json!("Zerodha"))]);
    }
}

fn other_kind(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens", "token_refresh"]);
    pipeline.job(expire_tokens).schedule(
        daily_at(["04:19"])
            .input(|_| Broker::Zerodha)
            .on_weekdays([chrono::Weekday::Mon])
            .varies_in(["uat1"], |s| s.every(6.hours())),
    );
    pipeline
        .job(token_refresh)
        .schedule(every(5.minutes()).between("09:00", "10:00").varies_in(["uat1"], |s| s.daily_at(["11:00"])));
}

#[tokio::test]
async fn a_variant_of_the_other_kind_keeps_the_schedule_s_input_and_days() {
    let schedules = Schedules::of(definition(other_kind), Some("uat1")).unwrap();
    let firings: Vec<_> = schedules
        .day(monday())
        .await
        .unwrap()
        .into_iter()
        .map(|firing| (firing.schedule, firing.occurrence.local().format("%H:%M").to_string(), firing.input))
        .collect();
    let zerodha = |at: &str| ("expire_tokens".to_owned(), at.to_owned(), json!("Zerodha"));
    assert_eq!(
        firings,
        [
            zerodha("00:00"),
            zerodha("06:00"),
            ("token_refresh".to_owned(), "11:00".to_owned(), json!(null)),
            zerodha("12:00"),
            zerodha("18:00"),
        ]
    );
    let tuesday = monday().succ_opt().unwrap();
    assert_eq!(schedules.on("expire_tokens", tuesday).await.unwrap(), Vec::new(), "only on Mondays");
    assert_eq!(problems(other_kind), Vec::<String>::new());
}

fn per_broker(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens", "intraday"]);
    pipeline.job(expire_tokens).schedules(daily_at(["04:19"]).for_each_input([
        Broker::Zerodha,
        Broker::AngelBroking,
        Broker::Icici,
    ]));
    pipeline.job(intraday).schedules(
        daily_at(["21:45"])
            .named("intraday_timeseries")
            .for_each_input([market("NSE", "Equity"), market("NSE", "F&O")]),
    );
}

#[tokio::test]
async fn for_each_input_makes_one_schedule_per_value_named_after_it() {
    let schedules = Schedules::of(definition(per_broker), Some("production")).unwrap();
    assert_eq!(
        schedules.names(),
        [
            "expire_tokens_angelbroking",
            "expire_tokens_icici",
            "expire_tokens_zerodha",
            "intraday_timeseries_nse_equity",
            "intraday_timeseries_nse_f_o",
        ]
    );
    let inputs: Vec<_> =
        schedules.day(monday()).await.unwrap().into_iter().map(|firing| (firing.schedule, firing.input)).collect();
    assert_eq!(
        inputs,
        [
            ("expire_tokens_angelbroking".to_owned(), json!("AngelBroking")),
            ("expire_tokens_icici".to_owned(), json!("Icici")),
            ("expire_tokens_zerodha".to_owned(), json!("Zerodha")),
            ("intraday_timeseries_nse_equity".to_owned(), json!({ "exchange": "NSE", "segment": "Equity" })),
            ("intraday_timeseries_nse_f_o".to_owned(), json!({ "exchange": "NSE", "segment": "F&O" })),
        ]
    );
}

fn per_broker_with_variants(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens"]);
    pipeline.job(expire_tokens).schedules(
        daily_at(["04:19"])
            .varies_in(["uat1"], |s| s.shifted(1.minutes()))
            .for_each_input([Broker::Zerodha, Broker::Icici]),
    );
}

#[tokio::test]
async fn each_schedule_of_for_each_input_keeps_the_variants() {
    let schedules = Schedules::of(definition(per_broker_with_variants), Some("uat1")).unwrap();
    let times: Vec<_> = schedules
        .day(monday())
        .await
        .unwrap()
        .into_iter()
        .map(|firing| (firing.schedule, firing.occurrence.local().format("%H:%M").to_string()))
        .collect();
    assert_eq!(
        times,
        [("expire_tokens_icici".into(), "04:20".into()), ("expire_tokens_zerodha".into(), "04:20".into())]
    );
}

fn problems(pipeline: fn(&mut Pipeline)) -> Vec<String> {
    check_problems(definition(pipeline)).map_or_else(|problems| problems.lines().to_vec(), |()| Vec::new())
}

fn assert_reported(problems: &[String], expected: &str) {
    assert!(problems.iter().any(|problem| problem == expected), "missing {expected:?} in {problems:#?}");
}

fn misuses(pipeline: &mut Pipeline) {
    the_rest(pipeline, &["expire_tokens", "intraday", "previous_day", "sync_banners"]);
    pipeline
        .job(sync_banners)
        .schedule(every(5.minutes()).stretched(0).named("stretched_zero"))
        .schedule(daily_at(["07:00"]).shifted(24.hours()).named("shifted_a_day"))
        .schedule(
            daily_at(["07:00"])
                .in_environments(["production", "uat1"])
                .varies_in(["uat2"], |s| s.shifted(1.minutes()))
                .named("outside_its_environments"),
        )
        .schedule(daily_at(["07:00"]).varies_in(["qa"], |s| s.shifted(1.minutes())).named("unknown_environment"))
        .schedule(
            daily_at(["07:00"])
                .varies_in(["uat1", "uat2"], |s| s.shifted(1.minutes()))
                .varies_in(["uat2"], |s| s.shifted(2.minutes()))
                .named("twice_for_one_environment"),
        )
        .schedule(daily_at(["07:00"]).named("renamed").varies_in(["uat1"], |s| s.named("renamed_uat1")))
        .schedule(daily_at(["07:00"]).named("moved").varies_in(["uat1"], |s| s.in_environments(["uat1"])))
        .schedule(daily_at(["07:00"]).named("new_input").varies_in(["uat1"], |s| s.input(|_| ())))
        .schedule(
            daily_at(["07:00"])
                .named("nested")
                .varies_in(["uat1"], |s| s.varies_in(["uat2"], |s| s.shifted(1.minutes()))),
        )
        .schedule(daily_at(["07:00"]).named("no_environment").varies_in(Vec::<&str>::new(), |s| s.shifted(1.minutes())))
        .schedule(daily_at(["07:00"]).named("built_anew").varies_in(["uat1"], |_| every(5.minutes())));
    pipeline.job(previous_day).schedule(daily_at(["03:00"]).varies_in(["uat1"], Schedule::for_previous_date)).schedule(
        daily_at(["03:30"])
            .named("previous_day_after")
            .for_previous_date()
            .varies_in(["uat1"], Schedule::only_after_job_dates),
    );
    pipeline.job(expire_tokens).schedules(daily_at(["04:19"]).for_each_input([Broker::Zerodha, Broker::Zerodha]));
    pipeline.job(intraday).schedules(daily_at(["21:45"]).for_each_input([market("", "")]));
}

#[test]
fn check_refuses_each_misuse_of_variants_shifts_stretches_and_inputs() {
    let problems = problems(misuses);
    for expected in [
        "stretched_zero: .stretched(0) leaves no interval; give a factor of 1 or more",
        "shifted_a_day: .shifted(…) moves times by less than a day; for another day use .on_weekdays(…) or a day rule",
        "outside_its_environments: it varies in uat2, where it does not exist: add uat2 to its .in_environments(…) or remove the variant",
        "unknown_environment: environment 'qa' is not one the definition lists",
        "twice_for_one_environment: two variants name uat2; give each environment one",
        "renamed: a variant changes its name; a variant changes only when the schedule fires, so change that on the schedule itself",
        "moved: a variant changes its environments; a variant changes only when the schedule fires, so change that on the schedule itself",
        "new_input: a variant changes its input; a variant changes only when the schedule fires, so change that on the schedule itself",
        "nested: a variant has variants of its own; a variant changes only when the schedule fires, so change that on the schedule itself",
        "no_environment: a variant names no environment; name one or remove it",
        "built_anew: a variant builds a new schedule; change the one it is given, such as |s| s.every(5.minutes()), so it keeps the schedule's other settings",
        "previous_day: a variant changes its .for_previous_date(); a variant changes only when the schedule fires, so change that on the schedule itself",
        "previous_day_after: a variant changes its .only_after_job_dates(); a variant changes only when the schedule fires, so change that on the schedule itself",
        "expire_tokens_zerodha: for_each_input gave two inputs this name; each input's text must differ",
        "intraday: for_each_input gave an input with no letters or digits to name its schedule by; give its type a Display that has some",
    ] {
        assert_reported(&problems, expected);
    }
}

#[test]
fn a_sound_definition_with_variants_and_inputs_has_no_problems() {
    for pipeline in
        [staggered as fn(&mut Pipeline), stretched, shifted_past_midnight, per_broker, per_broker_with_variants]
    {
        assert_eq!(problems(pipeline), Vec::<String>::new());
    }
}
