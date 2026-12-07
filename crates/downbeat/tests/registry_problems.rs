//! `check` reports each registry problem a definition can have, naming the task or schedule.
//! Every test builds its own definition; the tasks a test leaves out only add "no pipeline names
//! this task" problems, which the assertions ignore.

use std::time::Duration;

use downbeat::prelude::*;

#[task]
async fn plain(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn other(_run: Run) -> TaskResult<u32> {
    Ok(2)
}

#[task]
async fn takes_number(_run: Run, n: u32) -> TaskResult<u32> {
    Ok(n)
}

#[task]
async fn takes_pair(_run: Run, (a, b): (u32, u32)) -> TaskResult<u32> {
    Ok(a + b)
}

#[task]
async fn never_named(_run: Run) -> TaskResult<u32> {
    Ok(3)
}

/// A pipeline's name and the function that describes it.
type NamedPipeline<'a> = (&'a str, fn(&mut Pipeline));

fn problems_of(pipelines: &[NamedPipeline<'_>]) -> Vec<String> {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    for (name, pipeline) in pipelines {
        definition.pipeline(name, *pipeline);
    }
    downbeat::testing::check(definition).map_or_else(|problems| problems.lines().to_vec(), |_| Vec::new())
}

fn assert_reported(problems: &[String], expected: &str) {
    assert!(problems.iter().any(|problem| problem.starts_with(expected)), "missing {expected:?} in {problems:#?}");
}

fn only_plain(pipeline: &mut Pipeline) {
    pipeline.task(plain);
}

fn only_other(pipeline: &mut Pipeline) {
    pipeline.task(other);
}

#[test]
fn two_pipelines_with_one_name_are_reported() {
    let problems = problems_of(&[("reports", only_plain), ("reports", only_other)]);
    assert_reported(&problems, "reports: two pipelines have this name");
}

#[test]
fn a_task_in_two_pipelines_is_reported() {
    let problems = problems_of(&[("first", only_plain), ("second", only_plain)]);
    assert_reported(&problems, "plain: named in pipeline 'first' and again in 'second'");
}

fn shared_schedule_name(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(every(Duration::from_secs(60)).named("hourly"));
    pipeline.task(other).schedule(every(Duration::from_secs(60)).named("hourly"));
}

#[test]
fn two_schedules_with_one_name_are_reported() {
    let problems = problems_of(&[("p", shared_schedule_name)]);
    assert_reported(&problems, "hourly: two schedules have this name");
}

fn link_to_unknown(pipeline: &mut Pipeline) {
    pipeline.task(takes_number).after(never_named);
}

#[test]
fn a_link_to_a_task_in_no_pipeline_is_reported() {
    let problems = problems_of(&[("p", link_to_unknown)]);
    assert_reported(&problems, "takes_number: its parent 'never_named' is named in no pipeline");
}

fn parent_twice(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_pair).after((plain, plain));
}

#[test]
fn a_parent_listed_twice_is_reported() {
    let problems = problems_of(&[("p", parent_twice)]);
    assert_reported(&problems, "takes_pair: a parent is listed twice");
}

fn too_short_interval(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(every(Duration::from_millis(500)));
}

#[test]
fn an_interval_under_one_second_is_reported() {
    let problems = problems_of(&[("p", too_short_interval)]);
    assert_reported(&problems, "plain: the shortest interval is one second");
}

fn weekly_interval(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(every(7.days()));
}

fn daily_interval(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(every(1.days()));
}

#[test]
fn an_interval_over_one_day_is_reported() {
    let problems = problems_of(&[("p", weekly_interval)]);
    assert_reported(&problems, "plain: the longest interval is one day");

    let problems = problems_of(&[("p", daily_interval)]);
    assert!(!problems.iter().any(|problem| problem.contains("interval")), "one day is allowed: {problems:#?}");
}

fn day_zero(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(["07:00"]).on_days_of_month([0]));
}

fn day_thirty_two(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(["07:00"]).on_days_of_month([1, 32]));
}

#[test]
fn a_day_of_month_outside_1_to_31_is_reported() {
    for pipeline in [day_zero as fn(&mut Pipeline), day_thirty_two] {
        let problems = problems_of(&[("p", pipeline)]);
        assert_reported(&problems, "plain: days of the month run from 1 to 31");
    }
}

fn second_schedule_unnamed(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(["07:00"])).schedule(daily_at(["19:00"]));
}

#[test]
fn a_second_schedule_without_a_name_is_reported() {
    let problems = problems_of(&[("p", second_schedule_unnamed)]);
    assert_reported(&problems, "plain: a task's second schedule needs a name");
}

fn empty_daily_at(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(Vec::<&str>::new()));
}

#[test]
fn an_empty_daily_at_is_reported() {
    let problems = problems_of(&[("p", empty_daily_at)]);
    assert_reported(&problems, "plain: daily_at needs at least one time");
}

fn no_weekdays(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(["07:00"]).on_weekdays([]));
}

fn no_days_of_month(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(["07:00"]).on_days_of_month([]));
}

#[test]
fn an_empty_weekday_or_day_of_month_list_is_reported() {
    let problems = problems_of(&[("p", no_weekdays)]);
    assert_reported(&problems, "plain: its weekday list is empty, so it never fires");
    let problems = problems_of(&[("p", no_days_of_month)]);
    assert_reported(&problems, "plain: its list of days of the month is empty, so it never fires");
}

fn expires_in_seconds(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(every(10.minutes()).expire_after(30.seconds()));
}

fn expires_in_a_minute(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(every(10.minutes()).expire_after(1.minutes()));
}

#[test]
fn an_expiry_under_one_minute_is_reported() {
    let problems = problems_of(&[("p", expires_in_seconds)]);
    assert_reported(&problems, "plain: expire_after is under one minute");

    let problems = problems_of(&[("p", expires_in_a_minute)]);
    assert!(!problems.iter().any(|problem| problem.contains("expire_after")), "one minute is allowed: {problems:#?}");
}

// A literal limit that cannot work does not compile, so these are written as consts, which only
// `check` reads.
const ONE_ATTEMPT: u16 = 1;
const NO_ATTEMPTS: u16 = 0;
const NO_RUNS: u32 = 0;
const TEN_MINUTES: Duration = Duration::from_mins(10);
const ONE_MINUTE: Duration = Duration::from_mins(1);

#[task(attempts = ONE_ATTEMPT, retry_on = [Error, Timeout])]
async fn retries_without_attempts(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(attempts = ONE_ATTEMPT, backoff = 1.minutes())]
async fn backs_off_without_attempts(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(attempts = 2, retry_on = [Error, Timeout], backoff = 1.minutes())]
async fn retries_with_attempts(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn retry_limits(pipeline: &mut Pipeline) {
    pipeline.task(retries_without_attempts);
    pipeline.task(backs_off_without_attempts);
    pipeline.task(retries_with_attempts);
}

#[test]
fn a_retry_limit_with_one_attempt_is_reported() {
    let problems = problems_of(&[("p", retry_limits)]);
    assert_reported(&problems, "retries_without_attempts: retry_on has no effect with one attempt; set attempts");
    assert_reported(&problems, "backs_off_without_attempts: backoff has no effect with one attempt; set attempts");
    assert!(
        !problems.iter().any(|problem| problem.starts_with("retries_with_attempts")),
        "with attempts, retry_on and backoff are fine: {problems:#?}"
    );
}

#[task(attempts = NO_ATTEMPTS)]
async fn no_attempts(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(timeout = Duration::ZERO)]
async fn zero_timeout(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(recheck_every = Duration::ZERO)]
async fn zero_recheck(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(give_up_after = Duration::ZERO)]
async fn zero_give_up(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(keep_runs_at_most = NO_RUNS)]
async fn keeps_no_runs(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task(attempts = 2, backoff = TEN_MINUTES..=ONE_MINUTE)]
async fn backoff_above_its_max(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn zero_limits(pipeline: &mut Pipeline) {
    pipeline.task(no_attempts);
    pipeline.task(zero_timeout);
    pipeline.task(zero_recheck);
    pipeline.task(zero_give_up);
    pipeline.task(keeps_no_runs);
    pipeline.task(backoff_above_its_max);
}

#[test]
fn a_limit_that_cannot_work_is_reported() {
    let problems = problems_of(&[("p", zero_limits)]);
    assert_reported(&problems, "no_attempts: attempts must be 1 or more");
    assert_reported(&problems, "zero_timeout: timeout must be more than zero");
    assert_reported(&problems, "zero_recheck: recheck_every must be more than zero");
    assert_reported(&problems, "zero_give_up: give_up_after must be more than zero");
    assert_reported(&problems, "keeps_no_runs: keep_runs_at_most must be 1 or more");
    assert_reported(&problems, "backoff_above_its_max: backoff starts at 10m, above its maximum of 1m");
}
