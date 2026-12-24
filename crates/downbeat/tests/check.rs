//! `check` rejects every kind of mistake the compiler cannot catch, naming the task and the fix.

use downbeat::prelude::*;

#[task]
async fn first(_run: Run, _nothing: ()) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn second(_run: Run) -> TaskResult<u32> {
    Ok(2)
}

#[task]
async fn needs_both(_run: Run, (a, b): (u32, u32)) -> TaskResult<()> {
    let _ = (a, b);
    Ok(())
}

#[task]
async fn loop_a(_run: Run, n: u32) -> TaskResult<u32> {
    Ok(n)
}

#[task]
async fn loop_b(_run: Run, n: u32) -> TaskResult<u32> {
    Ok(n)
}

#[task]
async fn waits_on_itself(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn open_days(_date: Date) -> bool {
    true
}

fn broken(pipeline: &mut Pipeline) {
    pipeline.task(first).schedule(daily_at(time!("07:00")));
    pipeline.task(second).schedule(every(1.hours()));
    pipeline.task(needs_both).after((first, second).map(|both: (u32, u32)| both));
    pipeline.task(loop_a).after(loop_b);
    pipeline.task(loop_b).after(loop_a);
    pipeline.task(waits_on_itself).needs(waits_on_itself.done_within(1.hours()));
}

fn definition() -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("broken", broken);
    definition
}

#[test]
fn check_names_each_problem_and_its_fix() {
    let problems = downbeat::testing::check(definition()).unwrap_err();
    let problems = problems.lines();
    let expect = [
        "needs_both: its .map function after first and second is a closure; write it as a named function",
        "needs_both: its parents can never end in the same chain",
        "loop_a: its links form a cycle",
        "waits_on_itself: a task cannot need itself",
    ];
    for expected in expect {
        assert!(problems.iter().any(|problem| problem.starts_with(expected)), "missing {expected:?} in {problems:#?}");
    }
}

#[test]
fn check_refuses_shutdown_timings_that_cannot_fit_in_the_stop_window() {
    let settings = downbeat::Settings {
        time_to_stop: std::time::Duration::from_secs(25),
        shutdown_within: std::time::Duration::from_secs(30),
        ..downbeat::Settings::DEFAULT
    };
    let mut definition = Definition::new("UTC");
    definition = definition.settings(settings);
    let problems = downbeat::testing::check(definition).unwrap_err();
    let problems = problems.lines();
    assert!(
        problems.iter().any(|problem| problem.starts_with("settings:") && problem.contains("shutdown_within")),
        "{problems:#?}"
    );
}

#[task]
async fn undated(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn undated_with_dates(pipeline: &mut Pipeline) {
    pipeline.task(undated).dates(open_days).schedule(daily_at(time!("07:00")));
}

#[test]
fn a_task_that_does_not_read_its_date_may_have_a_dates_rule() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("undated", undated_with_dates);
    downbeat::testing::check(definition).unwrap();
}

// ---- Tasks that wait on each other through needs and links.

#[task]
async fn opens(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn closes(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn settles(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn weekdays(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

fn checked(pipeline: impl Fn(&mut Pipeline) + Send + Sync + 'static) -> Result<Vec<String>, Vec<String>> {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("p", pipeline);
    downbeat::testing::check(definition).map(|checked| checked.warnings).map_err(|problems| problems.lines().to_vec())
}

#[test]
fn tasks_that_need_each_other_on_the_same_date_are_refused() {
    let problems = checked(|pipeline| {
        pipeline.task(opens).schedule(daily_at(time!("09:00"))).needs(closes.done_on_same_date());
        pipeline.task(closes).schedule(daily_at(time!("17:00"))).needs(settles.done_on_same_date());
        pipeline.task(settles).schedule(daily_at(time!("18:00"))).needs(opens.done_on_same_date());
    })
    .unwrap_err();
    let expected = "closes: closes needs settles done on the same date, settles needs opens done on the same date \
                    and opens needs closes done on the same date, so none of them can succeed first: each of their \
                    runs is skipped or never created. Remove one of these needs or links";
    assert!(problems.iter().any(|problem| problem == expected), "{problems:#?}");
}

#[test]
fn a_task_that_needs_a_task_linked_after_it_is_refused() {
    let problems = checked(|pipeline| {
        pipeline.task(opens).schedule(daily_at(time!("09:00"))).needs(closes.done_on_same_date());
        pipeline.task(closes).after(opens);
    })
    .unwrap_err();
    let expected = "opens: opens needs closes done on the same date and closes runs only after opens, so none of \
                    them can succeed first: each of their runs is skipped or never created. Remove one of these needs \
                    or links";
    assert!(problems.iter().any(|problem| problem == expected), "{problems:#?}");
}

#[test]
fn tasks_that_need_each_other_within_a_time_are_a_warning() {
    let warnings = checked(|pipeline| {
        pipeline.task(opens).schedule(daily_at(time!("09:00"))).needs(closes.done_within(1.days()));
        pipeline.task(closes).schedule(daily_at(time!("17:00"))).needs(opens.done_within(1.days()));
    })
    .unwrap();
    let expected = "closes: closes needs opens done within 1d and opens needs closes done within 1d, so none of them \
                    can succeed first until one of them runs with ignore_conditions, and none can again once one of \
                    these needs goes unmet";
    assert!(warnings.iter().any(|warning| warning == expected), "{warnings:#?}");
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct Statement {
    account: u32,
    day: Date,
}

#[task]
async fn makes_statement(_run: Run, date: ForDate) -> TaskResult<Statement> {
    Ok(Statement { account: 7, day: *date })
}

#[task]
async fn files_statement(_run: Run, statement: Statement) -> TaskResult<()> {
    let _ = statement;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct ComparedStatement {
    account: u32,
    #[task_data(not_compared)]
    day: Date,
}

#[task]
async fn makes_compared_statement(_run: Run, date: ForDate) -> TaskResult<ComparedStatement> {
    Ok(ComparedStatement { account: 7, day: *date })
}

#[task]
async fn files_compared_statement(_run: Run, statement: ComparedStatement) -> TaskResult<()> {
    let _ = statement;
    Ok(())
}

#[test]
fn latest_date_only_on_an_input_its_parents_hand_over_is_a_warning_until_a_field_is_named() {
    let whole_input = checked(|pipeline| {
        pipeline.task(makes_statement);
        pipeline.task(files_statement).latest_date_only().after(makes_statement);
    })
    .unwrap();
    assert!(
        matches!(&whole_input[..], [warning] if warning.starts_with("files_statement: latest_date_only compares")),
        "{whole_input:#?}"
    );
    let one_field = checked(|pipeline| {
        pipeline.task(makes_statement);
        pipeline.task(files_statement).latest_date_only().one_at_a_time_per("account").after(makes_statement);
    });
    assert_eq!(one_field, Ok(Vec::new()));
    let not_compared = checked(|pipeline| {
        pipeline.task(makes_compared_statement);
        pipeline.task(files_compared_statement).latest_date_only().after(makes_compared_statement);
    });
    assert_eq!(not_compared, Ok(Vec::new()));
}

#[test]
fn needs_that_can_be_met_are_not_a_cycle() {
    let off_task = checked(|pipeline| {
        pipeline.task(opens).schedule(daily_at(time!("09:00"))).needs(closes.done_on_same_date());
        pipeline.task(closes).off_if(true, "no market here").needs(opens.done_on_same_date());
    });
    assert_eq!(off_task, Ok(Vec::new()), "a need on a task that is off is met");

    let child_with_a_schedule = checked(|pipeline| {
        pipeline.task(opens).schedule(daily_at(time!("09:00"))).needs(closes.done_on_same_date());
        pipeline.task(closes).after(opens).schedule(daily_at(time!("08:00")));
    });
    assert_eq!(child_with_a_schedule, Ok(Vec::new()), "the child's own schedule can meet the need");

    let child_with_another_link = checked(|pipeline| {
        pipeline.task(settles).schedule(daily_at(time!("08:00")));
        pipeline.task(opens).schedule(daily_at(time!("09:00"))).needs(closes.done_on_same_date());
        pipeline.task(closes).after(opens).or_after(settles);
    });
    assert_eq!(child_with_another_link, Ok(Vec::new()), "the child's other link can meet the need");
}

#[test]
fn same_date_needs_on_a_task_with_a_dates_rule_are_a_warning() {
    let warnings = checked(|pipeline| {
        pipeline.task(opens).schedule(daily_at(time!("09:00"))).needs(closes.done_on_same_date());
        pipeline.task(closes).dates(weekdays).schedule(daily_at(time!("17:00"))).needs(opens.done_on_same_date());
    })
    .unwrap();
    let expected = "closes: closes needs opens done on the same date and opens needs closes done on the same date, \
                    so none of them can succeed first on a date every one of them has";
    assert!(warnings.iter().any(|warning| warning == expected), "{warnings:#?}");
}

#[test]
fn a_wait_for_a_task_every_link_follows_is_a_warning() {
    let warnings = checked(|pipeline| {
        pipeline.task(opens).schedule(daily_at(time!("09:00")));
        pipeline.task(closes).after(opens).waits_for(opens.done_on_same_date());
    })
    .unwrap();
    let expected = "closes: it waits for opens, which every one of its links follows, so the wait always holds for a \
                    run a link starts";
    assert!(warnings.iter().any(|warning| warning == expected), "{warnings:#?}");
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Tagged {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Desks {
    desks: std::collections::HashSet<String>,
}

#[task]
async fn tags(_run: Run, _input: Tagged) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn tags_after(_run: Run, _input: Tagged) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn opens_desks(_run: Run, _input: Desks) -> TaskResult<()> {
    Ok(())
}

fn has_tags(_date: Date, input: &Tagged) -> bool {
    !input.tags.is_empty()
}

#[test]
fn check_refuses_a_fixed_input_that_does_not_read_back_or_never_hashes_the_same() {
    let definition = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
        let desks = ["north", "south"].map(String::from).into();
        // Its rule reads the input too, and says nothing more about it.
        p.task(tags).dates(has_tags).schedule(daily_at(time!("09:00")).with_input(Tagged { tags: Vec::new() }));
        p.task(second);
        p.task(tags_after).after(second.with_input(Tagged { tags: Vec::new() }));
        p.task(opens_desks).schedule(daily_at(time!("09:00")).with_input(Desks { desks }));
    });
    let problems = downbeat::testing::check(definition).unwrap_err();
    let starts = [
        "opens_desks: its input hashes differently each time it is read, so no run is the same work as another",
        "tags: its input cannot be used as tags's input, so every run would fail: missing field `tags`",
        "tags_after: its input cannot be used as tags_after's input, so every run would fail: missing field `tags`",
    ];
    assert_eq!(problems.lines().len(), starts.len(), "{problems}");
    for (line, start) in problems.lines().iter().zip(starts) {
        assert!(line.starts_with(start), "{line}");
    }
}

fn saturdays(date: Date) -> bool {
    date.weekday() == Weekday::Saturday
}

fn first_of_the_month(date: Date) -> bool {
    date.day() == 1
}

fn never(_date: Date) -> bool {
    false
}

fn next_morning(date: Date) -> civil::DateTime {
    date.tomorrow().unwrap().to_datetime(time!("06:00"))
}

#[test]
fn check_warns_about_a_schedule_that_never_does_any_work() {
    let definition = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
        p.task(second)
            .dates(weekdays)
            .schedule(daily_at(time!("09:00")).label("off_days").on(saturdays))
            .schedule(every(6.hours()).label("off_hours").on(saturdays))
            // Its first run is a week or more away.
            .schedule(every(6.hours()).label("month_starts").on(first_of_the_month));
        p.task(waits_on_itself).schedule(every(1.hours()).on(never));
        p.task(tags)
            .not_before(next_morning)
            .schedule(every(10.minutes()).with_input(Tagged { tags: vec!["a".into()] }));
    });
    let checked = downbeat::testing::check_from(definition, downbeat::date!("2026-11-23")).unwrap();
    let both = "there is no date from 2026-11-23 to 2027-11-23 on which its .on rule saturdays and second's dates rule \
                weekdays are both true, so it never runs";
    assert_eq!(
        checked.warnings,
        [
            format!("second_off_days: {both}"),
            format!("second_off_hours: {both}"),
            "tags: every run it would make from 2026-11-23 to 2027-11-23 is past its latest start or expires before \
             tags's not_before, so none can start; give it a window its times fall in"
                .to_owned(),
            "waits_on_itself: there is no date from 2026-11-23 to 2027-11-23 on which its .on rule never is true, so it \
             never runs"
                .to_owned(),
        ]
    );
}

// The task's rule leaves no date to pick, so the schedule's own rule is not to blame.
#[test]
fn check_blames_the_dates_rule_for_a_picked_date_the_task_never_has() {
    let definition = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
        p.task(second)
            .dates(never)
            .schedule(daily_at(time!("18:00")).label("latest").for_latest_date())
            .schedule(daily_at(time!("18:00")).label("latest_on").on(weekdays).for_latest_date())
            .schedule(every(6.hours()).label("month_starts").on(first_of_the_month).for_previous_date());
    });
    let checked = downbeat::testing::check_from(definition, downbeat::date!("2026-11-23")).unwrap();
    assert_eq!(checked.warnings.len(), 3, "{:#?}", checked.warnings);
    for warning in &checked.warnings {
        assert!(warning.contains("is one second's dates rule never turns off"), "{warning}");
    }
}

fn fails_in_2027(date: Date) -> bool {
    assert!(date.year() < 2027, "no calendar for {}", date.year());
    false
}

#[test]
fn check_reports_a_rule_that_fails_after_a_week_without_a_run() {
    let definition = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
        p.task(second).schedule(every(6.hours()).on(fails_in_2027));
    });
    let problems = downbeat::testing::check_from(definition, downbeat::date!("2026-11-23")).unwrap_err();
    assert_eq!(problems.lines().len(), 1, "{problems}");
    let line = &problems.lines()[0];
    assert!(line.starts_with("second: on 2027-01-01, ") && line.contains("no calendar for 2027"), "{line}");
}

fn fails_on_day_200(date: Date) -> bool {
    assert!(date != downbeat::date!("2027-06-11"), "day 200 boom");
    true
}

#[test]
fn check_catches_every_schedule_rule_panic_after_the_first_week() {
    let definition = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
        p.task(second).schedule(every(1.seconds()).on(fails_on_day_200));
    });
    let problems = downbeat::testing::check_from(definition, downbeat::date!("2026-11-23")).unwrap_err();
    let line = &problems.lines()[0];
    assert!(line.starts_with("second: on 2027-06-11, ") && line.contains("day 200 boom"), "{line}");
}
