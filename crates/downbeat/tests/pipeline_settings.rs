//! A task's settings written on its pipeline entry: each reaches `check`'s output, a second call
//! of a setter replaces the first, and `check` refuses what cannot work. Every test names both
//! tasks, because `check` refuses a task no pipeline names.

use downbeat::prelude::*;
use downbeat::{Queue, RetryOn};
use serde::{Deserialize, Serialize};

const REPORTS: Queue = Queue::named("reports");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Order {
    account: String,
    amount: u32,
}

#[allow(clippy::needless_pass_by_value, reason = "a dates rule takes the date by value")]
fn weekdays(date: NaiveDate) -> DateIs {
    use chrono::Datelike as _;
    DateIs::open_if(!matches!(date.weekday(), Weekday::Sat | Weekday::Sun), "the weekend")
}

fn is_large(order: &Order) -> bool {
    order.amount > 100
}

#[task]
async fn place_order(_run: Run, date: ForDate, order: Order) -> TaskResult<()> {
    let _ = (date, order);
    Ok(())
}

#[task]
async fn plain(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn every_setting(pipeline: &mut Pipeline) {
    pipeline
        .task(place_order)
        .queue(REPORTS)
        .priority(3)
        .timeout(2.hours())
        .kill_grace(30.seconds())
        .attempts(3)
        .backoff(1.minutes()..=20.minutes())
        .retry_on([RetryOn::Error, RetryOn::Timeout])
        .recheck_every(5.minutes())
        .give_up_after(12.hours())
        .one_per("account")
        .keep_runs_for(7.days())
        .keep_runs_at_most(50)
        .expect_success_every(26.hours())
        .dates(weekdays)
        .accepts(is_large)
        .if_changed()
        .latest_date_only();
    pipeline.task(plain);
}

fn checked(pipeline: fn(&mut Pipeline)) -> Result<String, Vec<String>> {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("p", pipeline);
    downbeat::testing::check(definition).map(|checked| checked.pipelines).map_err(|problems| problems.lines().to_vec())
}

fn problems_of(pipeline: fn(&mut Pipeline)) -> Vec<String> {
    checked(pipeline).err().unwrap_or_default()
}

#[test]
fn each_setter_reaches_check_output() {
    let printed = checked(every_setting).unwrap();
    for line in [
        "for dates by weekdays, the latest only",
        "if its input changed",
        "if is_large accepts its input",
        "queue reports",
        "priority 3",
        "timeout 2h",
        "kill grace 30s",
        "attempts 3, backoff 1m..=20m",
        "retry on error, timeout",
        "recheck every 5m",
        "give up after 12h",
        "one per account",
        "keep runs for 7d",
        "keep at most 50 runs",
        "expect success every 1d2h",
    ] {
        assert!(printed.contains(line), "missing {line:?} in\n{printed}");
    }
}

fn set_twice(pipeline: &mut Pipeline) {
    pipeline.task(plain).timeout(1.hours()).queue(REPORTS).timeout(2.hours());
    pipeline.task(place_order);
}

#[test]
fn a_second_call_replaces_the_first() {
    let printed = checked(set_twice).unwrap();
    assert!(printed.contains("timeout 2h") && !printed.contains("timeout 1h"), "{printed}");
}

fn one_per_typo(pipeline: &mut Pipeline) {
    pipeline.task(place_order).one_per("acount");
}

#[test]
fn one_per_names_a_field_of_the_input() {
    let problems = problems_of(one_per_typo);
    let expected = "place_order: one_per names \"acount\", which is not a field of its input (Order); its fields are account, amount";
    assert!(problems.iter().any(|problem| problem == expected), "{problems:#?}");
}

fn accepts_by_pointer(pipeline: &mut Pipeline) {
    let rule: fn(&Order) -> bool = is_large;
    pipeline.task(place_order).accepts(rule);
}

fn dates_by_pointer(pipeline: &mut Pipeline) {
    let rule: fn(NaiveDate) -> DateIs = weekdays;
    pipeline.task(place_order).dates(rule);
}

fn dates_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(place_order).dates(|_date: NaiveDate| DateIs::open());
}

#[test]
fn a_rule_must_be_a_named_function() {
    let pointer = "a function pointer or reference; write it as a named function";
    assert!(problems_of(accepts_by_pointer).contains(&format!("place_order: its accepts rule is {pointer}")));
    assert!(problems_of(dates_by_pointer).contains(&format!("place_order: its dates rule is {pointer}")));
    assert!(
        problems_of(dates_by_closure)
            .contains(&"place_order: its dates rule is a closure; write it as a named function".to_owned())
    );
}

fn schedules_three_ways(pipeline: &mut Pipeline) {
    let brokers = ["north", "south"];
    pipeline
        .task(plain)
        .schedule(daily_at([time!("01:00")]))
        .schedule(brokers.map(|broker| daily_at([time!("02:00")]).named(format!("plain_{broker}"))))
        .schedule(Some(daily_at([time!("03:00")]).named("plain_late")))
        .schedule(None);
    pipeline.task(place_order);
}

#[test]
fn one_schedule_method_takes_one_or_many() {
    let printed = checked(schedules_three_ways).unwrap();
    for name in ["plain_north", "plain_south", "plain_late"] {
        assert!(printed.contains(&format!("schedule ({name})")), "missing {name} in\n{printed}");
    }
    assert_eq!(printed.matches("schedule").count(), 4, "{printed}");
}
