//! `check`'s year-ahead pass calls every schedule's `.on` rule and every task's `dates` rule and time
//! functions over the year from today, and reports a rule or time function that panics, a schedule
//! input its task does not accept, a date whose `start_by` is not after its `not_before`, and a date
//! whose `finish_by` leaves less than one call of the task after its `not_before`, whether the entry
//! or the schedule sets the latest start, and a daily time past the latest start, or whose run's
//! `start_within` ends before its `not_before`, on every date it fires. A task no
//! schedule starts has its `dates` rule and time functions called for each day of the year too,
//! leaving out those that read the input, which only a schedule knows. Building a definition, as
//! every role does, never runs the pass.

use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// Panics on Sundays, which the year pass reaches within a week.
fn panics_on_sundays(date: Date) -> bool {
    assert!(date.weekday() != Weekday::Sunday, "no dates rule on Sundays");
    true
}

/// Panics on Saturdays, which the year pass reaches within a week.
fn panics_on_saturdays(date: Date) -> bool {
    assert!(date.weekday() != Weekday::Saturday, "no rule on Saturdays");
    true
}

/// Every date opens at 18:00.
fn opens_at_six_pm(date: Date) -> Timestamp {
    downbeat::time::at(date, time!("18:00"), "UTC")
}

/// Every date closes at 17:00, before `opens_at_six_pm`.
fn closes_at_five_pm(date: Date) -> Timestamp {
    downbeat::time::at(date, time!("17:00"), "UTC")
}

/// Opens at 09:00.
fn opens_at_nine(date: Date) -> Timestamp {
    downbeat::time::at(date, time!("09:00"), "UTC")
}

/// Panics on Sundays, which the year pass reaches within a week.
fn opens_at_nine_but_not_on_sundays(date: Date) -> Timestamp {
    assert!(date.weekday() != Weekday::Sunday, "no time on Sundays");
    opens_at_nine(date)
}

#[allow(clippy::trivially_copy_pass_by_ref)] // An accepts rule takes the input by reference.
fn positive(amount: &i32) -> bool {
    *amount > 0
}

#[task]
async fn rule_panics(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn dates_panic(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn window_backwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn window_forwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn time_panics(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `window_forwards`, with no schedule of its own.
#[task]
async fn follower_dates_panic(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Started only by hand.
#[task]
async fn by_hand_backwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Started only by hand, with a dates rule that reads its input, which the pass cannot know.
#[task]
async fn by_hand_with_input(_run: Run, amount: i32) -> TaskResult<()> {
    let _ = amount;
    Ok(())
}

#[allow(clippy::trivially_copy_pass_by_ref)] // A dates rule takes the input by reference.
fn panics_on_its_input(_date: Date, _amount: &i32) -> bool {
    panic!("the pass cannot know the input")
}

#[task]
async fn takes_an_amount(_run: Run, amount: i32) -> TaskResult<()> {
    let _ = amount;
    Ok(())
}

/// A schedule starts it, and its `ready_by` panics on Sundays.
#[task]
async fn ready_by_panics(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Started only by hand, and its `ready_by` panics on Sundays.
#[task]
async fn by_hand_ready_by_panics(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn troubles(pipeline: &mut Pipeline) {
    pipeline.task(rule_panics).schedule(daily_at(time!("09:00")).on(panics_on_saturdays));
    pipeline.task(dates_panic).dates(panics_on_sundays).schedule(daily_at(time!("09:00")));
    pipeline
        .task(window_backwards)
        .not_before(opens_at_six_pm)
        .start_by(closes_at_five_pm)
        .schedule(daily_at(time!("09:00")));
    pipeline
        .task(window_forwards)
        .not_before(opens_at_nine)
        .start_by(closes_at_five_pm)
        .schedule(daily_at(time!("09:00")));
    pipeline.task(time_panics).not_before(opens_at_nine_but_not_on_sundays).schedule(daily_at(time!("09:00")));
    pipeline
        .task(takes_an_amount)
        .accepts(positive)
        .schedule(daily_at(time!("09:00")).with_input(-5))
        .schedule(daily_at(time!("09:00")).with_input(5).label("a_good_amount"));
    pipeline.task(follower_dates_panic).dates(panics_on_sundays).after(window_forwards);
    pipeline.task(by_hand_backwards).not_before(opens_at_six_pm).start_by(closes_at_five_pm);
    pipeline.task(by_hand_with_input).dates(panics_on_its_input);
    pipeline.task(ready_by_panics).ready_by(opens_at_nine_but_not_on_sundays).schedule(daily_at(time!("09:00")));
    pipeline.task(by_hand_ready_by_panics).ready_by(opens_at_nine_but_not_on_sundays);
    pipeline.task(needs_an_hour).not_before(six_pm_local).finish_by(half_past_six_local).timeout(1.hours());
    pipeline.task(needs_ten_minutes).not_before(six_pm_local).finish_by(half_past_six_local).timeout(10.minutes());
    pipeline
        .task(confirms_too_late)
        .schedule(daily_at([time!("09:00"), time!("19:00")]).label("bucket_check").start_by(closes_at_five_pm));
    pipeline.task(entry_closes_first).start_by(closes_at_five_pm).schedule(daily_at(time!("19:00")));
    pipeline
        .task(schedule_window_backwards)
        .not_before(opens_at_six_pm)
        .schedule(daily_at(time!("09:00")).label("backwards_by_schedule").start_by(closes_at_five_pm));
}

fn definition() -> Definition {
    let mut definition = Definition::new("Europe/London");
    definition = definition.pipeline("troubles", troubles);
    definition = definition.pipeline("early", early_schedules);
    definition
}

fn problems() -> Vec<String> {
    downbeat::testing::check(definition()).unwrap_err().lines().to_vec()
}

fn has(problems: &[String], start: &str, part: &str) -> bool {
    problems.iter().any(|problem| problem.starts_with(start) && problem.contains(part))
}

#[test]
fn the_year_pass_reports_a_rule_that_panics_with_the_date() {
    let problems = problems();
    assert!(has(&problems, "rule_panics: ", "no rule on Saturdays"), "{problems:#?}");
    let line = problems.iter().find(|problem| problem.starts_with("rule_panics: ")).unwrap();
    let date = line.split_whitespace().find_map(|word| word.trim_matches(',').parse::<Date>().ok()).unwrap();
    assert_eq!(date.weekday(), Weekday::Saturday, "{line}");
    assert!(has(&problems, "dates_panic: ", "no dates rule on Sundays"), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_schedule_input_the_task_does_not_accept() {
    let problems = problems();
    assert!(has(&problems, "takes_an_amount: ", "positive"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("takes_an_amount_a_good_amount")), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_date_whose_start_by_is_not_after_its_not_before() {
    let problems = problems();
    let line = problems.iter().find(|problem| problem.starts_with("window_backwards: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(line.contains("start_by closes_at_five_pm") && line.contains("not_before opens_at_six_pm"), "{line}");
    assert!(!problems.iter().any(|problem| problem.starts_with("window_forwards")), "{problems:#?}");
}

#[test]
fn the_year_pass_reports_a_time_function_that_panics_with_the_date() {
    let problems = problems();
    assert!(has(&problems, "time_panics: ", "no time on Sundays"), "{problems:#?}");
    assert!(has(&problems, "time_panics: ", "opens_at_nine_but_not_on_sundays"), "{problems:#?}");
}

#[test]
fn the_year_pass_calls_a_ready_by_function_whether_or_not_a_schedule_starts_its_task() {
    let problems = problems();
    for task in ["by_hand_ready_by_panics: ", "ready_by_panics: "] {
        assert!(has(&problems, task, "no time on Sundays"), "{task}{problems:#?}");
        assert!(has(&problems, task, "opens_at_nine_but_not_on_sundays"), "{task}{problems:#?}");
    }
}

#[test]
fn the_year_pass_calls_the_dates_rule_of_a_task_no_schedule_starts() {
    let problems = problems();
    assert!(has(&problems, "follower_dates_panic: ", "no dates rule on Sundays"), "{problems:#?}");
    assert!(has(&problems, "by_hand_backwards: ", "closes_at_five_pm"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("by_hand_with_input")), "{problems:#?}");
}

#[test]
fn building_the_definition_never_runs_the_year_pass() {
    let schedules = Schedules::of(definition()).unwrap();
    assert!(schedules.names().contains(&"rule_panics".to_owned()));
}

/// 18:00 on the date, a local time in the definition's zone.
fn six_pm_local(date: Date) -> civil::DateTime {
    date.to_datetime(time!("18:00"))
}

/// 18:30 on the date, a local time: half an hour after `six_pm_local`.
fn half_past_six_local(date: Date) -> civil::DateTime {
    date.to_datetime(time!("18:30"))
}

#[task]
async fn needs_an_hour(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn needs_ten_minutes(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[test]
fn the_year_pass_reports_a_finish_by_too_soon_after_the_not_before_for_one_call() {
    let problems = problems();
    assert!(has(&problems, "needs_an_hour: ", "'s finish_by half_past_six_local, "), "{problems:#?}");
    assert!(has(&problems, "needs_an_hour: ", " is too soon after its not_before six_pm_local, "), "{problems:#?}");
    assert!(has(&problems, "needs_an_hour: ", ", for a call of up to 1h10s, so every run"), "{problems:#?}");
    assert!(!problems.iter().any(|problem| problem.starts_with("needs_ten_minutes")), "ten minutes and the grace fit");
}

#[task]
async fn confirms_too_late(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn entry_closes_first(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn schedule_window_backwards(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[test]
fn the_year_pass_reports_a_daily_time_past_the_latest_start_on_every_date() {
    let problems = problems();
    let line = problems.iter().find(|problem| problem.starts_with("confirms_too_late_bucket_check: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(line.contains("19:00") && line.contains("start_by closes_at_five_pm"), "{line}");
    assert!(!line.contains("09:00"), "09:00 is before the latest start: {line}");
    let line = problems.iter().find(|problem| problem.starts_with("entry_closes_first: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(
        line.contains("19:00") && line.contains("start_by closes_at_five_pm"),
        "the entry's start_by counts: {line}"
    );
}

#[test]
fn the_year_pass_reports_a_schedule_s_start_by_not_after_its_task_s_not_before() {
    let problems = problems();
    let line = problems.iter().find(|problem| problem.starts_with("schedule_window_backwards_backwards_by_schedule: "));
    let line = line.unwrap_or_else(|| panic!("{problems:#?}"));
    assert!(line.contains("start_by closes_at_five_pm") && line.contains("not_before opens_at_six_pm"), "{line}");
}

/// 16:00 on the date, a local time.
fn four_pm_local(date: Date) -> civil::DateTime {
    date.to_datetime(time!("16:00"))
}

#[task]
async fn expires_while_it_waits(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn waits_within_a_day(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// 16:00, but 09:30 on Sundays, which the year pass reaches within a week.
fn four_pm_but_early_on_sundays(date: Date) -> civil::DateTime {
    let early = date.weekday() == Weekday::Sunday;
    date.to_datetime(if early { time!("09:30") } else { time!("16:00") })
}

#[task]
async fn starts_in_time_on_sundays(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn polls_before_the_open(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn early_schedules(pipeline: &mut Pipeline) {
    pipeline
        .task(expires_while_it_waits)
        .not_before(four_pm_local)
        .start_within(1.hours())
        .schedule(daily_at(time!("09:00")));
    pipeline.task(waits_within_a_day).not_before(four_pm_local).schedule(daily_at(time!("09:00")));
    pipeline
        .task(starts_in_time_on_sundays)
        .not_before(four_pm_but_early_on_sundays)
        .start_within(1.hours())
        .schedule(daily_at(time!("09:00")));
    // Its runs before the not_before wait and expire quietly after one interval; the later ones run.
    pipeline.task(polls_before_the_open).not_before(four_pm_local).schedule(every(5.minutes()));
}

#[test]
fn the_year_pass_reports_a_daily_time_whose_run_expires_while_it_waits_on_every_date() {
    let problems = problems();
    let lines: Vec<&String> =
        problems.iter().filter(|problem| problem.starts_with("expires_while_it_waits: ")).collect();
    assert_eq!(lines.len(), 1, "{problems:#?}");
    let line = lines[0];
    assert!(
        line.contains("its time 09:00")
            && line.contains("not_before four_pm_local")
            && line.contains("start_within 1h")
            && line.contains("on every date it fires"),
        "{line}"
    );
    for fine in ["waits_within_a_day", "starts_in_time_on_sundays", "polls_before_the_open"] {
        assert!(!problems.iter().any(|problem| problem.starts_with(fine)), "{fine}: {problems:#?}");
    }
}

// The four warnings about a not-ready wait, from a Monday.

fn eight_pm_local(date: Date) -> civil::DateTime {
    date.to_datetime(time!("20:00"))
}

fn nine_am_local(date: Date) -> civil::DateTime {
    date.to_datetime(time!("09:00"))
}

fn ten_am_local(date: Date) -> civil::DateTime {
    date.to_datetime(time!("10:00"))
}

fn five_pm_local(date: Date) -> civil::DateTime {
    date.to_datetime(time!("17:00"))
}

/// 08:00 on the day after the date: before the next morning's time.
fn eight_next_morning(date: Date) -> civil::DateTime {
    date.tomorrow().unwrap().to_datetime(time!("08:00"))
}

fn every_day(_date: Date) -> bool {
    true
}

fn on_sundays(date: Date) -> bool {
    date.weekday() == Weekday::Sunday
}

#[task]
async fn ends_before_ready_by(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn special_day_ends_early(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn morning_follows(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn reaches_the_call_limit(_run: Run, which: i32) -> TaskResult<()> {
    let _ = which;
    Ok(())
}

#[task]
async fn waits_with_no_ready_by(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn bounded_with_no_ready_by(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn ready_after_start_by(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn ready_after_finish_by(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn ready_at_the_first_time(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn ready_after_the_first_time(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn not_ready_waits(pipeline: &mut Pipeline) {
    pipeline
        .task(ends_before_ready_by)
        .if_not_ready_wait_for_next_scheduled_time()
        .ready_by(eight_pm_local)
        .schedule(daily_at(time!("18:00")));
    pipeline
        .task(special_day_ends_early)
        .if_not_ready_wait_for_next_scheduled_time()
        .ready_by(eight_pm_local)
        .expire_quietly()
        .schedule(daily_at([time!("09:00"), time!("21:00")]).instead_on(on_sundays, time!("18:00")));
    pipeline
        .task(morning_follows)
        .if_not_ready_wait_for_next_scheduled_time()
        .ready_by(eight_next_morning)
        .dates(every_day)
        .schedule([
            daily_at(time!("18:00")).for_latest_date().label("evening"),
            daily_at(time!("09:00")).for_previous_date().label("morning"),
        ]);
    pipeline
        .task(reaches_the_call_limit)
        .if_not_ready_wait_for_next_scheduled_time()
        .ready_by(eight_pm_local)
        .schedule(daily_at(time!("18:00")).with_input(1).label("evening"))
        .schedule(every(1.seconds()).with_input(2).label("each_second"));
    pipeline
        .task(waits_with_no_ready_by)
        .if_not_ready_wait_for_next_scheduled_time()
        .schedule(daily_at(time!("09:00")));
    pipeline
        .task(bounded_with_no_ready_by)
        .if_not_ready_wait_for_next_scheduled_time()
        .start_within(2.hours())
        .schedule(daily_at(time!("09:00")));
    pipeline
        .task(ready_after_start_by)
        .ready_by(eight_pm_local)
        .start_by(five_pm_local)
        .schedule(daily_at(time!("09:00")));
    pipeline
        .task(ready_after_finish_by)
        .ready_by(eight_pm_local)
        .finish_by(half_past_six_local)
        .timeout(1.hours())
        .schedule(daily_at(time!("09:00")));
    pipeline.task(ready_at_the_first_time).ready_by(nine_am_local).schedule(daily_at([time!("09:00"), time!("12:00")]));
    pipeline
        .task(ready_after_the_first_time)
        .ready_by(ten_am_local)
        .schedule(daily_at([time!("09:00"), time!("12:00")]));
}

fn not_ready_warnings() -> Vec<String> {
    let definition = Definition::new("Europe/London").pipeline("waits", not_ready_waits);
    downbeat::testing::check_from(definition, civil::date(2027, 1, 4)).unwrap().warnings
}

fn warnings_of(warnings: &[String], task: &str) -> Vec<String> {
    warnings.iter().filter(|warning| warning.starts_with(&format!("{task}: "))).cloned().collect()
}

#[test]
fn a_last_scheduled_time_before_ready_by_warns() {
    let warnings = not_ready_warnings();
    assert_eq!(
        warnings_of(&warnings, "ends_before_ready_by"),
        [
            "ends_before_ready_by: on 2027-01-04 its last scheduled time, 2027-01-04 18:00 of ends_before_ready_by, is before its ready_by eight_pm_local, 2027-01-04 20:00: a run still not ready then expires instead of failing (365 such dates from 2027-01-04 to 2028-01-04); add a time at or after ready_by"
        ],
        "{warnings:#?}"
    );
    assert_eq!(
        warnings_of(&warnings, "special_day_ends_early"),
        [
            "special_day_ends_early: on 2027-01-10 its last scheduled time, 2027-01-10 18:00 of special_day_ends_early, is before its ready_by eight_pm_local, 2027-01-10 20:00: a run still not ready then expires instead of failing, and it expires quietly, so nothing needs attention (52 such dates from 2027-01-04 to 2028-01-04); add a time at or after ready_by"
        ],
        "{warnings:#?}"
    );
    assert_eq!(warnings_of(&warnings, "morning_follows"), Vec::<String>::new());
    // A sibling `every(1s)` schedule finishes all 366 days in O(1) without hitting a call limit,
    // so input 1's `evening` schedule (18:00 < 20:00 ready_by) is still checked and warned on.
    assert_eq!(
        warnings_of(&warnings, "reaches_the_call_limit"),
        [
            "reaches_the_call_limit: on 2027-01-04 its last scheduled time, 2027-01-04 18:00 of reaches_the_call_limit_evening, is before its ready_by eight_pm_local, 2027-01-04 20:00: a run still not ready then expires instead of failing (365 such dates from 2027-01-04 to 2028-01-04); add a time at or after ready_by"
        ],
        "{warnings:#?}"
    );
}

#[test]
fn the_flag_with_no_ready_by_warns_at_the_default_start_within() {
    let warnings = not_ready_warnings();
    assert_eq!(
        warnings_of(&warnings, "waits_with_no_ready_by"),
        [
            "waits_with_no_ready_by: it waits for the next scheduled time with no ready_by: after a date's last time a run still not ready waits until it expires, by default 24 hours after it was due; add .ready_by(…)"
        ],
        "{warnings:#?}"
    );
    assert_eq!(warnings_of(&warnings, "bounded_with_no_ready_by"), Vec::<String>::new());
}

#[test]
fn a_ready_by_after_the_latest_start_warns() {
    let warnings = not_ready_warnings();
    assert_eq!(
        warnings_of(&warnings, "ready_after_start_by"),
        [
            "ready_after_start_by: on 2027-01-04 its ready_by eight_pm_local, 2027-01-04 20:00, is after its latest start, set by start_by five_pm_local, 2027-01-04 17:00: no call can begin at or after it; move it earlier or drop it"
        ],
        "{warnings:#?}"
    );
    assert_eq!(
        warnings_of(&warnings, "ready_after_finish_by"),
        [
            "ready_after_finish_by: on 2027-01-04 its ready_by eight_pm_local, 2027-01-04 20:00, is after its latest start, set by finish_by half_past_six_local less a call of up to 1h10s, 2027-01-04 17:29:50: no call can begin at or after it; move it earlier or drop it"
        ],
        "{warnings:#?}"
    );
}

#[test]
fn a_ready_by_not_after_the_first_scheduled_time_warns() {
    let warnings = not_ready_warnings();
    assert_eq!(
        warnings_of(&warnings, "ready_at_the_first_time"),
        [
            "ready_at_the_first_time: on 2027-01-04 its ready_by nine_am_local, 2027-01-04 09:00, is not after its first scheduled time, 2027-01-04 09:00 of ready_at_the_first_time: a call that is not ready then fails at once (365 such dates from 2027-01-04 to 2028-01-04); move ready_by later or add an earlier time"
        ],
        "{warnings:#?}"
    );
    assert_eq!(warnings_of(&warnings, "ready_after_the_first_time"), Vec::<String>::new());
}

#[task]
async fn every_minute_daily(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn unscheduled_input_dates_backwards_window(_run: Run, amount: i32) -> TaskResult<()> {
    let _ = amount;
    Ok(())
}

#[test]
fn year_pass_handles_dense_daily_times_linearly_and_skips_windows_behind_input_dates() {
    let definition = Definition::new("UTC").pipeline("dense", |p: &mut Pipeline| {
        p.task(every_minute_daily).schedule(daily_at(times_every(1.minutes(), time!("00:00")..=time!("23:59"))));
        // Input-free window function may rely on an input-taking `dates` rule excluding Sundays, so
        // unscheduled tasks with input-taking `dates` must not trigger false-positive window errors.
        p.task(unscheduled_input_dates_backwards_window)
            .dates(panics_on_its_input)
            .not_before(opens_at_nine_but_not_on_sundays);
    });
    let began = std::time::Instant::now();
    downbeat::testing::check_from(definition, civil::date(2027, 1, 4)).unwrap();
    assert!(began.elapsed() < std::time::Duration::from_secs(5), "dense daily_at took {:?}", began.elapsed());
}
