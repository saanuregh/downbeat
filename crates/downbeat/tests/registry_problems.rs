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

#[task]
async fn after_either(_run: Run, n: u32) -> TaskResult<u32> {
    Ok(n)
}

fn parent_in_two_links(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain).or_after(plain.map(add_one));
}

#[test]
fn a_parent_in_two_links_of_one_child_is_reported() {
    let problems = problems_of(&[("p", parent_in_two_links)]);
    assert_reported(&problems, "takes_number: 'plain' is a parent in two of its links");
}

fn links_sharing_an_ancestor(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain);
    pipeline.task(after_either).after(plain).or_after(takes_number);
}

fn links_sharing_nothing(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(other);
    pipeline.task(after_either).after(plain).or_after(other);
}

#[test]
fn alternative_links_whose_parents_share_an_ancestor_are_reported() {
    let problems = problems_of(&[("p", links_sharing_an_ancestor)]);
    assert_reported(
        &problems,
        "after_either: its links after plain and after takes_number share the task 'plain', so one chain could create it twice",
    );

    let problems = problems_of(&[("p", links_sharing_nothing)]);
    assert!(
        !problems.iter().any(|problem| problem.starts_with("after_either")),
        "links with no common task are fine: {problems:#?}"
    );
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "a .when rule takes what the parents handed over by reference")]
fn is_positive(n: &u32) -> bool {
    *n > 0
}

fn when_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.when(|n: &u32| *n > 0));
}

fn when_by_function(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.when(is_positive));
}

fn when_by_reference(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.when(&is_positive));
}

fn when_by_box(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.when(Box::new(is_positive)));
}

fn when_by_pointer(pipeline: &mut Pipeline) {
    let rule: fn(&u32) -> bool = is_positive;
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.when(rule));
}

fn when_by_capturing_closure(pipeline: &mut Pipeline) {
    let least = std::hint::black_box(0_u32);
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.when(move |n: &u32| *n > least));
}

#[test]
fn a_when_rule_by_reference_box_or_pointer_is_refused() {
    let pointer =
        "takes_number: its .when rule after plain is a function pointer or reference; write it as a named function";
    for (form, pipeline) in [
        ("a reference", when_by_reference as fn(&mut Pipeline)),
        ("a box", when_by_box),
        ("a pointer", when_by_pointer),
    ] {
        let problems = problems_of(&[("p", pipeline)]);
        assert!(problems.iter().any(|problem| problem.starts_with(pointer)), "{form}: {problems:#?}");
    }
    let problems = problems_of(&[("p", when_by_capturing_closure)]);
    assert_reported(&problems, "takes_number: its .when rule after plain is a closure; write it as a named function");
}

#[test]
fn a_when_rule_written_as_a_closure_is_reported() {
    let problems = problems_of(&[("p", when_by_closure)]);
    assert_reported(&problems, "takes_number: its .when rule after plain is a closure; write it as a named function");
    let problems = problems_of(&[("p", when_by_function)]);
    assert!(!problems.iter().any(|problem| problem.starts_with("takes_number")), "a named rule is fine: {problems:#?}");
}

fn map_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.map(|n: u32| n + 1));
}

fn add_one(n: u32) -> u32 {
    n + 1
}

fn map_by_function(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(takes_number).after(plain.when(is_positive).map(add_one).when_changed());
}

#[test]
fn a_map_function_written_as_a_closure_is_reported() {
    let problems = problems_of(&[("p", map_by_closure)]);
    assert_reported(
        &problems,
        "takes_number: its .map function after plain is a closure; write it as a named function",
    );
    let problems = problems_of(&[("p", map_by_function)]);
    assert!(
        !problems.iter().any(|problem| problem.starts_with("takes_number")),
        "a named function is fine: {problems:#?}"
    );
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

fn second_schedule_unnamed(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(time!("07:00"))).schedule(daily_at(time!("19:00")));
}

#[test]
fn a_second_schedule_without_a_name_is_reported() {
    let problems = problems_of(&[("p", second_schedule_unnamed)]);
    assert_reported(&problems, "plain: a task's second schedule needs a name");
}

fn empty_daily_at(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(Vec::<chrono::NaiveTime>::new()));
}

#[test]
fn an_empty_daily_at_is_reported() {
    let problems = problems_of(&[("p", empty_daily_at)]);
    assert_reported(&problems, "plain: daily_at needs at least one time");
}

#[task]
async fn dated_report(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn weekdays(date: NaiveDate) -> bool {
    use chrono::Datelike as _;
    !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

fn two_date_pickers(pipeline: &mut Pipeline) {
    pipeline
        .task(dated_report)
        .dates(weekdays)
        .schedule(daily_at(time!("07:00")).for_previous_date().for_latest_date());
}

fn one_date_picker_twice(pipeline: &mut Pipeline) {
    pipeline.task(dated_report).dates(weekdays).schedule(daily_at(time!("07:00")).for_latest_date().for_latest_date());
}

fn one_date_picker(pipeline: &mut Pipeline) {
    pipeline.task(dated_report).dates(weekdays).schedule(daily_at(time!("07:00")).for_latest_date());
}

#[test]
fn a_schedule_with_two_date_pickers_is_reported() {
    let problems = problems_of(&[("p", two_date_pickers)]);
    assert_reported(&problems, "dated_report: it picks its runs' date twice");
    let problems = problems_of(&[("p", one_date_picker_twice)]);
    assert_reported(&problems, "dated_report: it picks its runs' date twice");
    let problems = problems_of(&[("p", one_date_picker)]);
    assert!(!problems.iter().any(|problem| problem.starts_with("dated_report")), "one picker is fine: {problems:#?}");
}

fn first_of_the_month(date: NaiveDate) -> bool {
    use chrono::Datelike as _;
    date.day() == 1
}

fn on_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(time!("07:00")).on(|date: NaiveDate| first_of_the_month(date)));
}

fn on_by_function(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(time!("07:00")).on(first_of_the_month));
}

#[test]
fn a_schedule_s_on_rule_written_as_a_closure_is_reported() {
    let problems = problems_of(&[("p", on_by_closure)]);
    assert_reported(&problems, "plain: its .on rule is a closure; write it as a named function");
    let problems = problems_of(&[("p", on_by_function)]);
    assert!(!problems.iter().any(|problem| problem.starts_with("plain")), "a named rule is fine: {problems:#?}");
}

fn at_six_pm(date: NaiveDate) -> chrono::NaiveDateTime {
    date.and_time(time!("18:00"))
}

fn not_before_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(dated_report).not_before(|date: NaiveDate| date.and_time(time!("18:00")));
}

fn start_by_and_finish_by_by_closure(pipeline: &mut Pipeline) {
    pipeline
        .task(dated_report)
        .start_by(|date: NaiveDate| date.and_time(time!("20:00")))
        .finish_by(|date: NaiveDate| date.and_time(time!("21:00")));
}

fn window_by_functions(pipeline: &mut Pipeline) {
    pipeline.task(dated_report).not_before(at_six_pm);
}

#[test]
fn a_time_function_written_as_a_closure_is_reported() {
    let problems = problems_of(&[("p", not_before_by_closure)]);
    assert_reported(&problems, "dated_report: its not_before function is a closure; write it as a named function");
    let problems = problems_of(&[("p", start_by_and_finish_by_by_closure)]);
    assert_reported(&problems, "dated_report: its start_by function is a closure; write it as a named function");
    assert_reported(&problems, "dated_report: its finish_by function is a closure; write it as a named function");
    let problems = problems_of(&[("p", window_by_functions)]);
    assert!(!problems.iter().any(|problem| problem.starts_with("dated_report")), "a named one is fine: {problems:#?}");
}

fn schedule_window_by_closures(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(
        daily_at(time!("07:00"))
            .not_before(|date: NaiveDate| date.and_time(time!("06:00")))
            .start_by(|date: NaiveDate| date.and_time(time!("20:00")))
            .finish_by(|date: NaiveDate| date.and_time(time!("21:00"))),
    );
}

fn schedule_window_by_functions(pipeline: &mut Pipeline) {
    pipeline
        .task(plain)
        .schedule(daily_at(time!("07:00")).start_by(at_six_pm).start_within(2.hours()).expire_quietly());
}

#[test]
fn a_schedule_s_time_function_written_as_a_closure_is_reported() {
    let problems = problems_of(&[("p", schedule_window_by_closures)]);
    assert_reported(&problems, "plain: its not_before function is a closure; write it as a named function");
    assert_reported(&problems, "plain: its start_by function is a closure; write it as a named function");
    assert_reported(&problems, "plain: its finish_by function is a closure; write it as a named function");
    let problems = problems_of(&[("p", schedule_window_by_functions)]);
    assert!(!problems.iter().any(|problem| problem.starts_with("plain")), "named ones are fine: {problems:#?}");
}

fn on_twice(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(time!("07:00")).on(first_of_the_month).on(weekdays));
}

fn window_settings_twice(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(
        daily_at(time!("07:00"))
            .start_by(at_six_pm)
            .start_by(at_six_pm)
            .start_within(1.hours())
            .start_within(2.hours())
            .expire_quietly()
            .expire_quietly(),
    );
}

#[test]
fn a_schedule_setting_given_twice_is_reported() {
    let problems = problems_of(&[("p", on_twice)]);
    assert_reported(&problems, "plain: .on is given twice, and the second would replace the first; keep one");
    let problems = problems_of(&[("p", window_settings_twice)]);
    for method in [".start_by", ".start_within", ".expire_quietly"] {
        assert_reported(&problems, &format!("plain: {method} is given twice"));
    }
}

#[task]
async fn retry_on_without_retries(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn retry_on_every_kind_without_retries(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn retry_after_without_retries(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn retry_after_the_default_without_retries(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn retry_settings_with_retries(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn retry_limits(pipeline: &mut Pipeline) {
    pipeline.task(retry_on_without_retries).retry_on([Failure::Error, Failure::Timeout]);
    // The default, written out: still refused, because without retries it does nothing.
    pipeline.task(retry_on_every_kind_without_retries).retry_on([Failure::Error, Failure::Timeout, Failure::Crash]);
    pipeline.task(retry_after_without_retries).retries(0).retry_after(Duration::from_mins(1));
    pipeline
        .task(retry_after_the_default_without_retries)
        .retry_after(Duration::from_secs(30)..=Duration::from_mins(10));
    pipeline
        .task(retry_settings_with_retries)
        .retries(1)
        .retry_on([Failure::Error, Failure::Timeout])
        .retry_after(Duration::from_mins(1));
}

#[test]
fn a_retry_setting_without_retries_is_reported() {
    let problems = problems_of(&[("p", retry_limits)]);
    let no_effect = "has no effect without retries; set retries to 1 or more";
    assert_reported(&problems, &format!("retry_on_without_retries: retry_on {no_effect}"));
    assert_reported(&problems, &format!("retry_on_every_kind_without_retries: retry_on {no_effect}"));
    assert_reported(&problems, &format!("retry_after_without_retries: retry_after {no_effect}"));
    assert_reported(&problems, &format!("retry_after_the_default_without_retries: retry_after {no_effect}"));
    assert!(
        !problems.iter().any(|problem| problem.starts_with("retry_settings_with_retries")),
        "with retries, retry_on and retry_after are fine: {problems:#?}"
    );
}

#[task]
async fn zero_timeout(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn zero_if_not_ready_wait(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn zero_start_within(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn keeps_no_runs(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn zero_time_to_stop(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn keeps_runs_for_no_time(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn expects_success_at_once(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn retry_after_above_its_max(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn zero_limits(pipeline: &mut Pipeline) {
    pipeline.task(zero_timeout).timeout(Duration::ZERO);
    pipeline.task(zero_if_not_ready_wait).if_not_ready_wait(Duration::ZERO);
    pipeline.task(zero_start_within).start_within(Duration::ZERO);
    pipeline.task(keeps_no_runs).keep_chains_at_most(0);
    pipeline.task(retry_after_above_its_max).retries(1).retry_after(Duration::from_mins(10)..=Duration::from_mins(1));
    pipeline.task(zero_time_to_stop).time_to_stop(Duration::ZERO);
    pipeline.task(keeps_runs_for_no_time).keep_runs_for(Duration::ZERO);
    pipeline.task(expects_success_at_once).expect_success_every(Duration::ZERO);
}

#[test]
fn a_limit_that_cannot_work_is_reported() {
    let problems = problems_of(&[("p", zero_limits)]);
    assert_reported(&problems, "zero_timeout: timeout must be more than zero");
    assert_reported(&problems, "zero_if_not_ready_wait: if_not_ready_wait must be more than zero");
    assert_reported(&problems, "zero_start_within: start_within must be more than zero");
    assert_reported(&problems, "keeps_no_runs: keep_chains_at_most must be 1 or more");
    assert_reported(&problems, "retry_after_above_its_max: retry_after starts at 10m, above its maximum of 1m");
    assert_reported(&problems, "zero_time_to_stop: time_to_stop must be more than zero");
    assert_reported(&problems, "keeps_runs_for_no_time: keep_runs_for must be more than zero");
    assert_reported(&problems, "expects_success_at_once: expect_success_every must be more than zero");
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "an accepts rule takes the input by reference")]
fn always(_input: &()) -> bool {
    true
}

fn accepts_without_input(pipeline: &mut Pipeline) {
    pipeline.task(plain).accepts(always);
}

#[test]
fn accepts_without_an_input_is_reported() {
    let problems = problems_of(&[("p", accepts_without_input)]);
    assert_reported(&problems, "plain: accepts needs a task that takes an input; it tests the input");
}
