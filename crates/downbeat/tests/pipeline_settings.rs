//! A task's settings written on its pipeline entry: each reaches `check`'s output, a second call
//! of a setter replaces the first, and `check` refuses what cannot work.

use downbeat::prelude::*;
use downbeat::{Backoff, Failure, Queue};
use serde::{Deserialize, Serialize};

const REPORTS: Queue = Queue::named("reports");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Order {
    account: String,
    amount: u32,
}

#[allow(clippy::needless_pass_by_value, reason = "a dates rule takes the date by value")]
fn weekdays(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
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
        .time_to_stop(30.seconds())
        .retries(2)
        .retry_after(1.minutes()..=20.minutes())
        .retry_on([Failure::Error, Failure::Timeout])
        .if_not_ready_wait(5.minutes())
        .if_not_ready_wait_for_next_scheduled_time()
        .start_within(12.hours())
        .expire_quietly()
        .one_at_a_time_per("account")
        .keep_runs_for(7.days())
        .keep_chains_at_most(50)
        .expect_success_every(26.hours())
        .dates(weekdays)
        .accepts(is_large)
        .latest_date_only()
        .schedule(daily_at(time!("18:00")).with_input(Order { account: "a".to_owned(), amount: 500 }));
    pipeline.task(plain);
}

fn checked(pipeline: fn(&mut Pipeline)) -> Result<String, Vec<String>> {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("p", pipeline);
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
        "if is_large accepts its input",
        "queue reports",
        "priority 3",
        "timeout 2h",
        "time to stop 30s",
        "retries 2, retry after 1m..=20m",
        "retry on error, timeout",
        "if not ready wait for the next scheduled time, otherwise 5m",
        "start within 12h",
        "expires quietly",
        "one at a time per account",
        "keep runs for 7d",
        "keep at most 50 chains",
        "expect success every 1d2h",
    ] {
        assert!(printed.contains(line), "missing {line:?} in\n{printed}");
    }
}

#[test]
fn each_setting_reads_back_from_its_getter() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("p", every_setting);
    let checked = downbeat::testing::check(definition).unwrap();
    let task = checked.task(place_order);
    assert_eq!(task.time_to_stop, 30.seconds());
    let limits = &task.limits;
    assert_eq!(limits.queue(), REPORTS);
    assert_eq!(limits.priority(), 3);
    assert_eq!(limits.timeout(), 2.hours());
    assert_eq!(limits.retries(), 2);
    assert_eq!(limits.retry_after(), Backoff::from(1.minutes()..=20.minutes()));
    assert_eq!(limits.retry_on(), vec![Failure::Error, Failure::Timeout]);
    assert_eq!(limits.if_not_ready_wait(), 5.minutes());
    assert!(limits.if_not_ready_wait_for_next_scheduled_time());
    assert_eq!(limits.start_within(), 12.hours());
    assert!(limits.expire_quietly());
    assert_eq!(limits.one_at_a_time_per(), Some("account"));
    assert_eq!(limits.keep_runs_for(), 7.days());
    assert_eq!(limits.keep_chains_at_most(), Some(50));
    assert_eq!(limits.expect_success_every(), Some(26.hours()));
}

#[test]
fn time_to_stop_is_the_definitions_when_the_entry_sets_none() {
    let mut definition = Definition::new("UTC");
    definition = definition.settings(Settings { time_to_stop: 20.seconds(), ..Settings::DEFAULT });
    definition = definition.pipeline("p", every_setting);
    let checked = downbeat::testing::check(definition).unwrap();
    assert_eq!(checked.task("plain").time_to_stop, 20.seconds());
    assert_eq!(checked.task(place_order).time_to_stop, 30.seconds());
}

fn at_eight_pm(date: Date) -> civil::DateTime {
    date.to_datetime(time!("20:00"))
}

fn waits_for_its_schedule(pipeline: &mut Pipeline) {
    pipeline.task(plain).if_not_ready_wait_for_next_scheduled_time().ready_by(at_eight_pm).schedule(daily_at([
        time!("18:00"),
        time!("19:00"),
        time!("21:00"),
    ]));
    pipeline.task(place_order);
}

#[test]
fn waiting_for_the_next_scheduled_time_and_a_ready_by_reach_check_output() {
    let printed = checked(waits_for_its_schedule).unwrap();
    for line in ["if not ready wait for the next scheduled time", "ready by at_eight_pm"] {
        assert!(printed.contains(line), "missing {line:?} in\n{printed}");
    }
}

fn waits_for_a_schedule_it_lacks(pipeline: &mut Pipeline) {
    pipeline.task(plain).if_not_ready_wait_for_next_scheduled_time();
    pipeline.task(place_order);
}

fn waits_for_an_every_schedule(pipeline: &mut Pipeline) {
    pipeline.task(plain).if_not_ready_wait_for_next_scheduled_time().schedule(every(10.minutes()));
    pipeline.task(place_order);
}

#[test]
fn waiting_for_the_next_scheduled_time_needs_a_daily_at_schedule() {
    let expected = "plain: if_not_ready_wait_for_next_scheduled_time() needs a daily_at schedule, whose \
                    times wake its waiting runs; add one, or wait for a duration";
    for pipeline in [waits_for_a_schedule_it_lacks, waits_for_an_every_schedule] {
        let problems = problems_of(pipeline);
        assert!(problems.iter().any(|problem| problem == expected), "{problems:#?}");
    }
}

fn flag_then_duration(pipeline: &mut Pipeline) {
    pipeline
        .task(plain)
        .if_not_ready_wait_for_next_scheduled_time()
        .if_not_ready_wait(5.minutes())
        .schedule(daily_at(time!("18:00")));
}

fn duration_then_flag(pipeline: &mut Pipeline) {
    pipeline
        .task(plain)
        .if_not_ready_wait(5.minutes())
        .if_not_ready_wait_for_next_scheduled_time()
        .schedule(daily_at(time!("18:00")));
}

#[test]
fn the_two_not_ready_setters_are_independent() {
    for pipeline in [flag_then_duration, duration_then_flag] {
        let printed = checked(pipeline).unwrap();
        let line = "if not ready wait for the next scheduled time, otherwise 5m";
        assert!(printed.contains(line), "missing {line:?} in\n{printed}");
    }
}

fn one_at_a_time_per_typo(pipeline: &mut Pipeline) {
    pipeline.task(place_order).one_at_a_time_per("acount");
}

#[test]
fn one_at_a_time_per_names_a_field_of_the_input() {
    let problems = problems_of(one_at_a_time_per_typo);
    let expected = "place_order: one_at_a_time_per names \"acount\", which is not a field of its input (Order); its fields are account, amount";
    assert!(problems.iter().any(|problem| problem == expected), "{problems:#?}");
}

/// Read as `account` and written as `acct`: a run's stored input holds `acct`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Transfer {
    #[serde(rename(serialize = "acct", deserialize = "account"))]
    account: String,
}

#[task]
async fn transfer(_run: Run, sent: Transfer) -> TaskResult<()> {
    let _ = sent;
    Ok(())
}

fn one_at_a_time_per_written_name(pipeline: &mut Pipeline) {
    pipeline.task(transfer).one_at_a_time_per("acct");
}

fn one_at_a_time_per_read_name(pipeline: &mut Pipeline) {
    pipeline.task(transfer).one_at_a_time_per("account");
}

#[test]
fn one_at_a_time_per_names_the_field_as_the_input_is_written() {
    assert!(checked(one_at_a_time_per_written_name).is_ok(), "{:#?}", checked(one_at_a_time_per_written_name));
    let problems = problems_of(one_at_a_time_per_read_name);
    let expected = "transfer: one_at_a_time_per names \"account\", which is not a field of its input (Transfer); its fields are acct";
    assert!(problems.iter().any(|problem| problem == expected), "{problems:#?}");
}

fn accepts_by_pointer(pipeline: &mut Pipeline) {
    let rule: fn(&Order) -> bool = is_large;
    pipeline.task(place_order).accepts(rule);
}

fn dates_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(place_order).dates(|_date: Date| true);
}

#[test]
fn a_rule_must_be_a_named_function() {
    let pointer = "a function pointer or reference; write it as a named function";
    assert!(problems_of(accepts_by_pointer).contains(&format!("place_order: its accepts rule is {pointer}")));
    assert!(
        problems_of(dates_by_closure)
            .contains(&"place_order: its dates rule is a closure; write it as a named function".to_owned())
    );
}

fn schedules_three_ways(pipeline: &mut Pipeline) {
    let brokers = ["north", "south"];
    pipeline
        .task(plain)
        .schedule(daily_at(time!("01:00")))
        .schedule(brokers.map(|broker| daily_at(time!("02:00")).label(broker)))
        .schedule(Some(daily_at(time!("03:00")).label("late")))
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
