//! `check` reports each registry problem a definition can have, naming the task or schedule.
//! Every test builds its own definition.

use std::time::Duration;

use downbeat::prelude::*;

#[path = "registry_problems/task_waits.rs"]
mod task_waits;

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
    let mut definition = Definition::new("UTC");
    for (name, pipeline) in pipelines {
        definition = definition.pipeline(name, *pipeline);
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

#[task(name = "plain")]
async fn plain_again(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

fn two_named_plain(pipeline: &mut Pipeline) {
    pipeline.task(plain);
    pipeline.task(plain_again);
}

#[task(name = "nightly report")]
async fn spaced_name(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

fn names_with_spaces(pipeline: &mut Pipeline) {
    pipeline.task(spaced_name);
    pipeline.task(plain).schedule(every(Duration::from_secs(60)).label("every minute"));
    pipeline.task(other).schedule(every(Duration::from_secs(60)).label("Every_minute-2"));
}

#[test]
fn a_task_or_schedule_name_with_other_characters_is_reported() {
    let problems = problems_of(&[("p", names_with_spaces)]);
    assert_reported(
        &problems,
        "nightly report: a task's name has only ASCII letters, digits, `_` and `-`; give it another with name = \"…\"",
    );
    assert_reported(
        &problems,
        "plain_every minute: a schedule's name has only ASCII letters, digits, `_` and `-`; give it another .label(\"…\")",
    );
    assert!(!problems.iter().any(|problem| problem.starts_with("other_Every_minute-2")), "{problems:#?}");
}

#[test]
fn two_tasks_with_one_name_are_reported() {
    let problems = problems_of(&[("p", two_named_plain)]);
    assert_reported(&problems, "plain: two tasks have this name; give one of them another with name = \"…\"");
}

fn shared_schedule_name(pipeline: &mut Pipeline) {
    pipeline
        .task(plain)
        .schedule(every(Duration::from_secs(60)).label("hourly"))
        .schedule(every(Duration::from_secs(60)).label("hourly"));
}

#[test]
fn two_schedules_with_one_name_are_reported() {
    let problems = problems_of(&[("p", shared_schedule_name)]);
    assert_reported(&problems, "plain_hourly: two schedules have this name; give one of them another label");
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
    assert_reported(&problems, "plain: a task's second schedule needs a label");
}

fn empty_daily_at(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(Vec::<Time>::new()));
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

fn weekdays(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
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

fn first_of_the_month(date: Date) -> bool {
    date.day() == 1
}

fn on_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(time!("07:00")).on(|date: Date| first_of_the_month(date)));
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

fn at_six_pm(date: Date) -> civil::DateTime {
    date.to_datetime(time!("18:00"))
}

fn not_before_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(dated_report).not_before(|date: Date| date.to_datetime(time!("18:00")));
}

fn start_by_and_finish_by_by_closure(pipeline: &mut Pipeline) {
    pipeline
        .task(dated_report)
        .start_by(|date: Date| date.to_datetime(time!("20:00")))
        .finish_by(|date: Date| date.to_datetime(time!("21:00")));
}

fn ready_by_by_closure(pipeline: &mut Pipeline) {
    pipeline.task(dated_report).ready_by(|date: Date| date.to_datetime(time!("20:30")));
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
    let problems = problems_of(&[("p", ready_by_by_closure)]);
    assert_reported(&problems, "dated_report: its ready_by function is a closure; write it as a named function");
    let problems = problems_of(&[("p", window_by_functions)]);
    assert!(!problems.iter().any(|problem| problem.starts_with("dated_report")), "a named one is fine: {problems:#?}");
}

fn schedule_window_by_closures(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(
        daily_at(time!("07:00"))
            .start_by(|date: Date| date.to_datetime(time!("20:00")))
            .finish_by(|date: Date| date.to_datetime(time!("21:00"))),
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

fn at_eight_pm(date: Date) -> civil::DateTime {
    date.to_datetime(time!("20:00"))
}

fn setters_given_twice(pipeline: &mut Pipeline) {
    pipeline.task(dated_report).timeout(1.minutes()).start_by(at_six_pm).timeout(2.minutes()).start_by(at_eight_pm);
}

#[test]
fn an_entry_setter_given_twice_is_refused() {
    let problems = problems_of(&[("p", setters_given_twice)]);
    assert_reported(
        &problems,
        "dated_report: .timeout is given twice, and the second would replace the first; keep one",
    );
    assert_reported(
        &problems,
        "dated_report: .start_by is given twice, and the second would replace the first; keep one",
    );
}

fn setters_that_add(pipeline: &mut Pipeline) {
    pipeline
        .task(plain)
        .schedule(daily_at(time!("07:00")).label("morning"))
        .schedule(daily_at(time!("19:00")).label("evening"))
        .needs(other.done_within(1.hours()))
        .needs(never_named.done_within(1.hours()))
        .off_if(false, "not here")
        .off_if(false, "not there");
    pipeline.task(other);
    pipeline.task(never_named);
}

#[test]
fn setters_that_add_may_repeat() {
    let problems = problems_of(&[("p", setters_that_add)]);
    assert!(problems.is_empty(), "adding setters may repeat: {problems:#?}");
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct SkipSerInput {
    account: String,
    #[serde(skip_serializing)]
    ephemeral: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
struct TransparentInput {
    account: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(from = "String", into = "String")]
struct ConvertedInput {
    account: String,
}

impl From<String> for ConvertedInput {
    fn from(account: String) -> Self {
        Self { account }
    }
}

impl From<ConvertedInput> for String {
    fn from(input: ConvertedInput) -> Self {
        input.account
    }
}

#[task]
async fn with_skip_ser(_run: Run, _input: SkipSerInput) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn with_transparent(_run: Run, _input: TransparentInput) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn with_converted(_run: Run, _input: ConvertedInput) -> TaskResult<()> {
    Ok(())
}

fn bad_one_at_a_time_per_fields(pipeline: &mut Pipeline) {
    pipeline.task(with_skip_ser).one_at_a_time_per("ephemeral");
    pipeline.task(with_transparent).one_at_a_time_per("account");
    pipeline.task(with_converted).one_at_a_time_per("account");
}

#[test]
fn one_at_a_time_per_rejects_fields_not_written_as_json_keys() {
    let problems = problems_of(&[("p", bad_one_at_a_time_per_fields)]);
    assert_reported(
        &problems,
        "with_skip_ser: one_at_a_time_per names \"ephemeral\", which SkipSerInput does not write",
    );
    assert_reported(
        &problems,
        "with_transparent: one_at_a_time_per names \"account\", which TransparentInput does not write",
    );
    assert_reported(
        &problems,
        "with_converted: one_at_a_time_per names \"account\", which ConvertedInput does not write",
    );
}

fn labelled_before_unlabelled(pipeline: &mut Pipeline) {
    pipeline.task(plain).schedule(daily_at(time!("19:00")).label("evening")).schedule(daily_at(time!("07:00")));
}

fn labelled_then_two_unlabelled(pipeline: &mut Pipeline) {
    pipeline
        .task(plain)
        .schedule(daily_at(time!("19:00")).label("evening"))
        .schedule(daily_at(time!("07:00")))
        .schedule(daily_at(time!("12:00")));
}

#[test]
fn schedule_label_validation_is_independent_of_order() {
    assert!(problems_of(&[("p", labelled_before_unlabelled)]).is_empty());
    let problems = problems_of(&[("p", labelled_then_two_unlabelled)]);
    assert_reported(&problems, "plain: a task's second schedule needs a label");
}
