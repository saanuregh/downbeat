//! `check` reports each registry problem a definition can have, naming the job or schedule.
//! Every test builds its own definition; the jobs a test leaves out only add "no pipeline names
//! this job" problems, which the assertions ignore.

use std::time::Duration;

use downbeat::prelude::*;

#[job]
async fn plain(_run: Run) -> JobResult<u32> {
    Ok(1)
}

#[job]
async fn other(_run: Run) -> JobResult<u32> {
    Ok(2)
}

#[job]
async fn takes_number(_run: Run, n: u32) -> JobResult<u32> {
    Ok(n)
}

#[job]
async fn takes_pair(_run: Run, (a, b): (u32, u32)) -> JobResult<u32> {
    Ok(a + b)
}

#[job]
async fn never_named(_run: Run) -> JobResult<u32> {
    Ok(3)
}

/// A pipeline's name and the function that describes it.
type NamedPipeline<'a> = (&'a str, fn(&mut Pipeline));

fn problems_of(pipelines: &[NamedPipeline<'_>]) -> Vec<String> {
    let mut definition = Definition::new("UTC");
    for (name, pipeline) in pipelines {
        definition.pipeline(name, *pipeline);
    }
    downbeat::testing::check_problems(definition).map_or_else(|problems| problems.lines().to_vec(), |()| Vec::new())
}

fn assert_reported(problems: &[String], expected: &str) {
    assert!(problems.iter().any(|problem| problem.starts_with(expected)), "missing {expected:?} in {problems:#?}");
}

fn only_plain(pipeline: &mut Pipeline) {
    pipeline.job(plain);
}

fn only_other(pipeline: &mut Pipeline) {
    pipeline.job(other);
}

#[test]
fn two_pipelines_with_one_name_are_reported() {
    let problems = problems_of(&[("reports", only_plain), ("reports", only_other)]);
    assert_reported(&problems, "reports: two pipelines have this name");
}

#[test]
fn a_job_in_two_pipelines_is_reported() {
    let problems = problems_of(&[("first", only_plain), ("second", only_plain)]);
    assert_reported(&problems, "plain: named in pipeline 'first' and again in 'second'");
}

fn shared_schedule_name(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(every(Duration::from_secs(60)).named("hourly"));
    pipeline.job(other).schedule(every(Duration::from_secs(60)).named("hourly"));
}

#[test]
fn two_schedules_with_one_name_are_reported() {
    let problems = problems_of(&[("p", shared_schedule_name)]);
    assert_reported(&problems, "hourly: two schedules have this name");
}

fn link_to_unknown(pipeline: &mut Pipeline) {
    pipeline.job(takes_number).after(never_named);
}

#[test]
fn a_link_to_a_job_in_no_pipeline_is_reported() {
    let problems = problems_of(&[("p", link_to_unknown)]);
    assert_reported(&problems, "takes_number: its parent 'never_named' is named in no pipeline");
}

fn parent_twice(pipeline: &mut Pipeline) {
    pipeline.job(plain);
    pipeline.job(takes_pair).after((plain, plain));
}

#[test]
fn a_parent_listed_twice_is_reported() {
    let problems = problems_of(&[("p", parent_twice)]);
    assert_reported(&problems, "takes_pair: a parent is listed twice");
}

fn done_for_without_input(pipeline: &mut Pipeline) {
    pipeline.job(plain);
    pipeline.job(takes_number).needs(plain.done_for(|_: &u32| ()));
}

#[test]
fn done_for_on_a_job_with_no_input_is_reported() {
    let problems = problems_of(&[("p", done_for_without_input)]);
    assert_reported(&problems, "takes_number: 'plain' takes no input; use done_within(…) instead of done_for(…)");
}

fn too_short_interval(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(every(Duration::from_millis(500)));
}

#[test]
fn an_interval_under_one_second_is_reported() {
    let problems = problems_of(&[("p", too_short_interval)]);
    assert_reported(&problems, "plain: the shortest interval is one second");
}

fn in_no_environment(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"]).in_environments(Vec::<&str>::new()));
}

#[test]
fn an_empty_environment_list_is_reported() {
    let problems = problems_of(&[("p", in_no_environment)]);
    assert_reported(&problems, "plain: its environment list is empty, so it never fires");
}

fn weekly_interval(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(every(7.days()));
}

fn daily_interval(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(every(1.days()));
}

#[test]
fn an_interval_over_one_day_is_reported() {
    let problems = problems_of(&[("p", weekly_interval)]);
    assert_reported(&problems, "plain: the longest interval is one day");

    let problems = problems_of(&[("p", daily_interval)]);
    assert!(!problems.iter().any(|problem| problem.contains("interval")), "one day is allowed: {problems:#?}");
}

fn day_zero(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"]).on_days_of_month([0]));
}

fn day_thirty_two(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"]).on_days_of_month([1, 32]));
}

#[test]
fn a_day_of_month_outside_1_to_31_is_reported() {
    for pipeline in [day_zero as fn(&mut Pipeline), day_thirty_two] {
        let problems = problems_of(&[("p", pipeline)]);
        assert_reported(&problems, "plain: days of the month run from 1 to 31");
    }
}

fn second_schedule_unnamed(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"])).schedule(daily_at(["19:00"]));
}

#[test]
fn a_second_schedule_without_a_name_is_reported() {
    let problems = problems_of(&[("p", second_schedule_unnamed)]);
    assert_reported(&problems, "plain: a job's second schedule needs a name");
}

fn empty_daily_at(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(Vec::<&str>::new()));
}

#[test]
fn an_empty_daily_at_is_reported() {
    let problems = problems_of(&[("p", empty_daily_at)]);
    assert_reported(&problems, "plain: daily_at needs at least one time");
}

fn unknown_schedule_zone(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"]).in_zone("Mars/Olympus_Mons"));
}

#[test]
fn an_unknown_zone_is_reported_for_a_schedule_and_for_the_definition() {
    let problems = problems_of(&[("p", unknown_schedule_zone)]);
    assert_reported(&problems, "plain: 'Mars/Olympus_Mons' is not a time zone");

    let mut definition = Definition::new("Mars/Olympus_Mons");
    definition.pipeline("p", only_plain);
    assert_reported(
        downbeat::testing::check_problems(definition).unwrap_err().lines(),
        "definition: 'Mars/Olympus_Mons' is not a time zone",
    );
}

fn no_weekdays(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"]).on_weekdays([]));
}

fn no_days_of_month(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"]).on_days_of_month([]));
}

#[test]
fn an_empty_weekday_or_day_of_month_list_is_reported() {
    let problems = problems_of(&[("p", no_weekdays)]);
    assert_reported(&problems, "plain: its weekday list is empty, so it never fires");
    let problems = problems_of(&[("p", no_days_of_month)]);
    assert_reported(&problems, "plain: its list of days of the month is empty, so it never fires");
}

fn expires_in_seconds(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(every(10.minutes()).expire_after(30.seconds()));
}

fn expires_in_a_minute(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(every(10.minutes()).expire_after(1.minutes()));
}

#[test]
fn an_expiry_under_one_minute_is_reported() {
    let problems = problems_of(&[("p", expires_in_seconds)]);
    assert_reported(&problems, "plain: expire_after is under one minute");

    let problems = problems_of(&[("p", expires_in_a_minute)]);
    assert!(!problems.iter().any(|problem| problem.contains("expire_after")), "one minute is allowed: {problems:#?}");
}

#[derive(Debug)]
struct Holidays;

fn named_rule(_date: NaiveDate, _holidays: &Holidays) -> DateIs {
    DateIs::Open
}

fn named_day_rule(_date: NaiveDate, _holidays: &Holidays) -> Day {
    Day::Normal
}

fn named_ready_rule(_date: NaiveDate, _holidays: &Holidays) -> Option<chrono::DateTime<chrono::Utc>> {
    None
}

#[job(dates = |_: NaiveDate, _: &Holidays| DateIs::Open)]
async fn dated_by_closure(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

#[job(not_before = |_: NaiveDate, _: &Holidays| -> Option<chrono::DateTime<chrono::Utc>> { None })]
async fn ready_by_closure(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

#[job(not_after = |_: NaiveDate, _: &Holidays| -> Option<chrono::DateTime<chrono::Utc>> { None })]
async fn deadline_by_closure(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

#[job(dates = named_rule, not_before = named_ready_rule, not_after = named_ready_rule)]
async fn dated_by_named(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

fn closure_day_rule(pipeline: &mut Pipeline) {
    pipeline.job(plain).schedule(daily_at(["07:00"]).day_rule(|_: NaiveDate, _: &Holidays| Day::Normal));
}

fn closure_dates_rule(pipeline: &mut Pipeline) {
    pipeline.job(dated_by_closure);
}

fn closure_not_before_rule(pipeline: &mut Pipeline) {
    pipeline.job(ready_by_closure);
}

fn closure_not_after_rule(pipeline: &mut Pipeline) {
    pipeline.job(deadline_by_closure);
}

fn named_rules(pipeline: &mut Pipeline) {
    pipeline.job(dated_by_named).schedule(daily_at(["07:00"]).day_rule(named_day_rule));
}

#[test]
fn a_day_rule_written_as_a_closure_is_reported() {
    let problems = problems_of(&[("p", closure_day_rule)]);
    assert_reported(&problems, "plain: its day rule is a closure; write it as a named function");
    let problems = problems_of(&[("p", closure_dates_rule)]);
    assert_reported(&problems, "dated_by_closure: its dates rule is a closure; write it as a named function");
    let problems = problems_of(&[("p", closure_not_before_rule)]);
    assert_reported(&problems, "ready_by_closure: its not_before rule is a closure; write it as a named function");
    let problems = problems_of(&[("p", closure_not_after_rule)]);
    assert_reported(&problems, "deadline_by_closure: its not_after rule is a closure; write it as a named function");

    let problems = problems_of(&[("p", named_rules)]);
    assert!(!problems.iter().any(|problem| problem.contains("is a closure")), "named rules are fine: {problems:#?}");
    assert_reported(&problems, "dated_by_named: its not_before rule named_ready_rule takes &");
    assert_reported(&problems, "dated_by_named: its not_after rule named_ready_rule takes &");
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "an only_if test takes the input by reference")]
fn is_positive(number: &u32) -> bool {
    *number > 0
}

fn closure_condition(pipeline: &mut Pipeline) {
    pipeline.job(plain);
    pipeline.job(takes_number).after(plain).only_if(|number: &u32| *number > 0);
}

fn named_condition(pipeline: &mut Pipeline) {
    pipeline.job(plain);
    pipeline.job(takes_number).after(plain).only_if(is_positive);
}

#[test]
fn an_only_if_test_written_as_a_closure_is_reported() {
    let problems = problems_of(&[("p", closure_condition)]);
    assert_reported(&problems, "takes_number: its only_if test is a closure; write it as a named function");

    let problems = problems_of(&[("p", named_condition)]);
    assert!(!problems.iter().any(|problem| problem.contains("is a closure")), "a named test is fine: {problems:#?}");
}

fn is_nonzero<N: PartialEq + Default>(number: &N) -> bool {
    *number != N::default()
}

fn pointer_condition(pipeline: &mut Pipeline) {
    pipeline.job(plain);
    pipeline.job(takes_number).after(plain).only_if(is_positive as fn(&u32) -> bool);
}

fn generic_condition(pipeline: &mut Pipeline) {
    pipeline.job(plain);
    pipeline.job(takes_number).after(plain).only_if(is_nonzero::<u32>);
}

#[test]
fn an_only_if_test_without_a_name_is_reported_and_a_generic_one_is_named() {
    let problems = problems_of(&[("p", pointer_condition)]);
    assert_reported(&problems, "takes_number: its only_if test is not a named function; write it as a named function");

    let problems = problems_of(&[("p", generic_condition)]);
    assert!(!problems.iter().any(|problem| problem.contains("only_if")), "a generic function is named: {problems:#?}");
}

fn other_rule(_date: NaiveDate, _holidays: &Holidays) -> DateIs {
    DateIs::Open
}

#[job]
async fn dated_plain(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

#[job(dates = other_rule)]
async fn dated_by_other(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

#[job]
async fn dated_join(_run: Run, date: ForDate, (a, b): (NaiveDate, NaiveDate)) -> JobResult<NaiveDate> {
    let _ = b;
    Ok(a.max(*date))
}

#[job(dates = named_rule)]
async fn dated_join_with_its_own(_run: Run, date: ForDate, (a, b): (NaiveDate, NaiveDate)) -> JobResult<NaiveDate> {
    let _ = b;
    Ok(a.max(*date))
}

fn join_of_two_rules(pipeline: &mut Pipeline) {
    pipeline.job(dated_by_named);
    pipeline.job(dated_by_other);
    pipeline.job(dated_join).after((dated_by_named, dated_by_other));
}

fn join_of_two_rules_with_its_own(pipeline: &mut Pipeline) {
    pipeline.job(dated_by_named);
    pipeline.job(dated_by_other);
    pipeline.job(dated_join_with_its_own).after((dated_by_named, dated_by_other));
}

fn join_of_one_rule(pipeline: &mut Pipeline) {
    pipeline.job(dated_by_named);
    pipeline.job(dated_plain);
    pipeline.job(dated_join).after((dated_by_named, dated_plain));
}

#[test]
fn a_join_whose_parents_have_different_dates_rules_is_reported_until_it_names_its_own() {
    let problems = problems_of(&[("p", join_of_two_rules)]);
    assert_reported(&problems, "dated_join: follows parents with different dates rules");
    for fine in [join_of_two_rules_with_its_own, join_of_one_rule] {
        let problems = problems_of(&[("p", fine)]);
        assert!(!problems.iter().any(|problem| problem.contains("dates rules")), "{problems:#?}");
    }
}

#[job(retry_on = [Error, Timeout])]
async fn retries_without_attempts(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(backoff = 1.minutes())]
async fn backs_off_without_attempts(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(attempts = 2, retry_on = [Error, Timeout], backoff = 1.minutes())]
async fn retries_with_attempts(_run: Run) -> JobResult<()> {
    Ok(())
}

fn retry_policies(pipeline: &mut Pipeline) {
    pipeline.job(retries_without_attempts);
    pipeline.job(backs_off_without_attempts);
    pipeline.job(retries_with_attempts);
}

#[test]
fn a_retry_policy_with_one_attempt_is_reported() {
    let problems = problems_of(&[("p", retry_policies)]);
    assert_reported(&problems, "retries_without_attempts: retry_on has no effect with one attempt; set attempts");
    assert_reported(&problems, "backs_off_without_attempts: backoff has no effect with one attempt; set attempts");
    assert!(
        !problems.iter().any(|problem| problem.starts_with("retries_with_attempts")),
        "with attempts, retry_on and backoff are fine: {problems:#?}"
    );
}

#[job(attempts = 0)]
async fn no_attempts(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(timeout = Duration::ZERO)]
async fn zero_timeout(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(recheck_every = Duration::ZERO)]
async fn zero_recheck(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(give_up_after = Duration::ZERO)]
async fn zero_give_up(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(keep_runs_at_most = 0)]
async fn keeps_no_runs(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(attempts = 2, backoff = 10.minutes()..=1.minutes())]
async fn backoff_above_its_max(_run: Run) -> JobResult<()> {
    Ok(())
}

fn zero_policies(pipeline: &mut Pipeline) {
    pipeline.job(no_attempts);
    pipeline.job(zero_timeout);
    pipeline.job(zero_recheck);
    pipeline.job(zero_give_up);
    pipeline.job(keeps_no_runs);
    pipeline.job(backoff_above_its_max);
}

#[test]
fn a_policy_that_cannot_work_is_reported() {
    let problems = problems_of(&[("p", zero_policies)]);
    assert_reported(&problems, "no_attempts: attempts must be 1 or more");
    assert_reported(&problems, "zero_timeout: timeout must be more than zero");
    assert_reported(&problems, "zero_recheck: recheck_every must be more than zero");
    assert_reported(&problems, "zero_give_up: give_up_after must be more than zero");
    assert_reported(&problems, "keeps_no_runs: keep_runs_at_most must be 1 or more");
    assert_reported(&problems, "backoff_above_its_max: backoff starts at 10m, above its maximum of 1m");
}

#[test]
fn a_type_provided_twice_is_reported() {
    let mut definition = Definition::new("UTC");
    definition.pipeline("p", only_plain);
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(7_u64) });
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(8_u64) });
    let problems = downbeat::testing::check_problems(definition).unwrap_err();
    assert_reported(problems.lines(), "definition: u64 is provided twice");
}

#[job(environments = [])]
async fn exists_nowhere(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(environments = ["production", "prodution"])]
async fn misspelt_environment(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(environments = ["production"])]
async fn production_only(_run: Run) -> JobResult<()> {
    Ok(())
}

fn job_environments(pipeline: &mut Pipeline) {
    pipeline.job(exists_nowhere);
    pipeline.job(misspelt_environment);
    pipeline.job(production_only).schedule(daily_at(["02:00"]).in_environments(["production", "staging"]));
}

/// A definition that lists `production` and `staging`, with these pipelines.
fn in_two_environments(pipeline: fn(&mut Pipeline)) -> Definition {
    let mut definition = Definition::new("UTC");
    definition.environments(["production", "staging"]);
    definition.pipeline("p", pipeline);
    definition
}

#[test]
fn a_job_s_empty_or_unknown_environments_and_a_schedule_outside_them_are_reported() {
    let problems = downbeat::testing::check_problems(in_two_environments(job_environments)).unwrap_err();
    let problems = problems.lines();
    assert_reported(problems, "exists_nowhere: its environments list is empty, so the job exists nowhere");
    assert_reported(problems, "misspelt_environment: environment 'prodution' is not one the definition lists");
    assert_reported(
        problems,
        "production_only: it is limited to staging, where its job does not exist: remove staging from its .in_environments(…) or add it to the job's environments",
    );
}
