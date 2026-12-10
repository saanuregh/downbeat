//! Tasks for tests of dated tasks: the date a run is for, how children inherit it,
//! which dates a task has (one that does not read its date too), when a date is ready, and the rules that read it. The
//! schedules here exist only in the `Firing` schedule group, which tests drive one engine step at a
//! time, and `Rules`, where they never fire.

use chrono::{DateTime, Utc};
use downbeat::prelude::*;

use crate::{AppState, ScheduleGroup, Text};

/// A date is valid on odd days of the month only.
pub fn odd_days(date: NaiveDate) -> bool {
    !chrono::Datelike::day(&date).is_multiple_of(2)
}

/// Every date but yesterday is valid: today always is, and the date before today is not, so a
/// schedule for the date before must pass over one.
fn all_but_yesterday(date: NaiveDate) -> bool {
    let yesterday = chrono::Utc::now().date_naive().pred_opt().unwrap_or(date);
    date != yesterday
}

/// Started by two schedules: one for its occurrence's date, one whose rule chooses the valid date
/// before it.
#[task]
pub async fn dated_clock(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// The root of a dated chain, started by hand; says which date it ran for.
#[task]
pub async fn dated_parent(_run: Run, date: ForDate, input: Text) -> TaskResult<Text> {
    Ok(Text { text: format!("{} on {date}", input.text) })
}

/// Follows `dated_parent`; only odd dates are valid for it.
#[task]
pub async fn dated_child(_run: Run, date: ForDate, input: Text) -> TaskResult<Text> {
    Ok(Text { text: format!("{} then {date}", input.text) })
}

/// Follows `dated_parent`, skipped when its parent handed over what it handed over behind its last
/// success for the date.
#[task]
pub async fn dated_when_changed(_run: Run, date: ForDate, input: Text) -> TaskResult<Text> {
    let _ = date;
    Ok(input)
}

/// Takes no date; its child, which reads one, gets this run's date.
#[task]
pub async fn undated_parent(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `undated_parent`.
#[task]
pub async fn dated_after_undated(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Takes no date, between two that read it: follows `dated_parent`.
#[task]
pub async fn undated_middle(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Follows `undated_middle`, whose date it gets, the chain's.
#[task]
pub async fn dated_after_middle(_run: Run, date: ForDate, input: Text) -> TaskResult<Text> {
    Ok(Text { text: format!("{} at last on {date}", input.text) })
}

/// Dated, no input.
#[task]
pub async fn dated_target(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Needs `dated_parent` to have succeeded for the same date.
#[task]
pub async fn needs_same_date(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Runs only for the latest date.
#[task]
pub async fn latest_only(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// A dated program task: its function and its program both see the date. It prints both, and fails
/// when they differ.
#[program]
pub fn dated_program(date: ForDate) -> Program {
    crate::shell(
        r#"echo "$TASK_DATE $FROM_FUNCTION"; [ "$TASK_DATE" = "$FROM_FUNCTION" ] || { echo "TASK_DATE is '$TASK_DATE'" >&2; exit 1; }"#,
    )
    .env("FROM_FUNCTION", date)
}

/// Every date before today is valid, so today never is.
fn before_today(date: NaiveDate) -> bool {
    date < chrono::Utc::now().date_naive()
}

/// Dated, with no date of today: running its schedule now is for its latest date, yesterday.
#[task]
pub async fn yesterday_at_most(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// The root of a chain whose followers name the same `dates` rule: only odd dates are its.
#[task]
pub async fn odd_root(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `odd_root` and names the same `dates` rule.
#[task]
pub async fn odd_follower(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `odd_follower` and names the same `dates` rule.
#[task]
pub async fn odd_last(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// The same dates as `odd_days`, by another rule.
fn odd_days_by_another_rule(date: NaiveDate) -> bool {
    odd_days(date)
}

/// Follows `odd_root` with a `dates` rule of its own that turns off the same dates.
#[task]
pub async fn odd_by_its_own_rule(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Follows `odd_root`, names the same `dates` rule, and needs `dated_target` for the same date.
#[task]
pub async fn odd_needs_dated_target(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `odd_root` with no `dates` rule, so it has every date, the root's days off included.
#[task]
pub async fn every_date_follower(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Today is off.
fn today_off(date: NaiveDate) -> bool {
    date != chrono::Utc::now().date_naive()
}

/// Takes no date, with dates that leave out today.
#[task]
pub async fn undated_today_off(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// An `accepts` rule that panics, to show that the `dates` rule is asked first.
fn panics_when_asked(_market: &Text) -> bool {
    panic!("accepts was asked before the dates rule")
}

/// Takes no date, with dates that leave out today, and an `accepts` rule that panics.
#[task]
pub async fn today_off_accepts_panics(_run: Run, market: Text) -> TaskResult<()> {
    let _ = market;
    Ok(())
}

/// A market's dates, by its input: the market named `closed` has none.
fn market_open(_date: NaiveDate, market: &Text) -> bool {
    market.text != "closed"
}

/// Dated, for one market, with the market's own dates.
#[task]
pub async fn market_dated(_run: Run, date: ForDate, market: Text) -> TaskResult<Text> {
    Ok(Text { text: format!("{} on {date}", market.text) })
}

/// Dated by its market, and hands over the market named `closed`.
#[task]
pub async fn closes_the_market(_run: Run, date: ForDate, market: Text) -> TaskResult<Text> {
    let _ = (date, market);
    Ok(Text { text: "closed".into() })
}

/// Follows `closes_the_market` and names the same `dates` rule, which turns its input's dates off.
#[task]
pub async fn after_the_market_closes(_run: Run, date: ForDate, market: Text) -> TaskResult<Text> {
    let _ = date;
    Ok(market)
}

/// A date is ready a century after it, so no run waits it out.
fn ready_in_a_century(date: NaiveDate) -> Option<DateTime<Utc>> {
    date.checked_add_days(chrono::Days::new(36_500)).map(|ready| ready.and_time(chrono::NaiveTime::MIN).and_utc())
}

/// Dated, with dates that are never ready.
#[task]
pub async fn never_ready(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// A date is ready when it has ended: today is not, yesterday is.
fn ready_after_its_day(date: NaiveDate) -> Option<DateTime<Utc>> {
    date.succ_opt().map(|next| next.and_time(chrono::NaiveTime::MIN).and_utc())
}

/// Dated, each date ready once it has ended.
#[task]
pub async fn ready_when_ended(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Needs `odd_root` for the same date, whose even dates are off.
#[task]
pub async fn needs_odd_root(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// A date's runs start by its first instant: today's latest start has passed, a later date's has not.
fn by_its_midnight(date: NaiveDate) -> DateTime<Utc> {
    date.and_time(chrono::NaiveTime::MIN).and_utc()
}

/// Dated, with runs that may start no later than their date's midnight.
#[task]
pub async fn starts_by_midnight(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// As `starts_by_midnight`, with an entry whose expired runs need no attention.
#[task]
pub async fn starts_by_midnight_quietly(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `starts_by_midnight` with the same `start_by` function.
#[task]
pub async fn follows_by_midnight(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// The same latest start as `by_its_midnight`, by another rule.
fn by_its_own_midnight(date: NaiveDate) -> DateTime<Utc> {
    by_its_midnight(date)
}

/// Follows `starts_by_midnight` with a `start_by` function of its own.
#[task]
pub async fn follows_by_own_midnight(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// The time by which a run of `deadline_in_input` must start, if any.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, TaskData)]
pub struct Deadline {
    pub at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The latest start its input names, whatever the date; none when it names none.
fn by_the_input(_date: NaiveDate, deadline: &Deadline) -> Option<DateTime<Utc>> {
    deadline.at
}

/// Takes no date; its first call outlasts its latest start and fails, so its second may not start.
#[task]
pub async fn deadline_in_input(run: Run, deadline: Deadline) -> TaskResult<()> {
    if run.retries_so_far() == 0 {
        let left = deadline.at.map_or_default(|at| (at - chrono::Utc::now()).to_std().unwrap_or_default());
        tokio::time::sleep(left + std::time::Duration::from_millis(200)).await;
        return Err(TaskError::msg("fails on purpose after its latest start"));
    }
    Ok(())
}

/// When a run of `waits_then_expires` may start, and by when; `None` sets no bound.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, TaskData)]
pub struct Window {
    pub not_before: Option<DateTime<Utc>>,
    pub start_by: Option<DateTime<Utc>>,
}

/// Its input's `not_before`, whatever the date.
fn window_opens(_date: NaiveDate, window: &Window) -> Option<DateTime<Utc>> {
    window.not_before
}

/// Its input's `start_by`, whatever the date.
fn window_closes(_date: NaiveDate, window: &Window) -> Option<DateTime<Utc>> {
    window.start_by
}

/// Takes no date; a run waits for its window to open, and expires once it has closed.
#[task]
pub async fn waits_then_expires(_run: Run, window: Window) -> TaskResult<()> {
    let _ = window;
    Ok(())
}

/// When a run of `finishes_by_input` must end, by when it must start if at all, and how long its
/// first call takes before it fails.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, TaskData)]
pub struct FinishBy {
    pub at: DateTime<Utc>,
    pub start_by: Option<DateTime<Utc>>,
    pub first_call_ms: u64,
}

/// The deadline its input names, whatever the date.
fn finish_by_the_input(_date: NaiveDate, finish: &FinishBy) -> DateTime<Utc> {
    finish.at
}

/// The latest start its input names, if any, whatever the date.
fn start_by_the_input(_date: NaiveDate, finish: &FinishBy) -> Option<DateTime<Utc>> {
    finish.start_by
}

/// Takes no date; a call lasts at most 6s (a 5s timeout and 1s of time to stop). With `first_call_ms`,
/// its first call fails after that long.
#[task]
pub async fn finishes_by_input(run: Run, finish: FinishBy) -> TaskResult<()> {
    if run.retries_so_far() == 0 && finish.first_call_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(finish.first_call_ms)).await;
        return Err(TaskError::msg("fails on purpose"));
    }
    Ok(())
}

pub(crate) fn dated_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules];
    const FIRING: &[ScheduleGroup] = &[ScheduleGroup::Firing];
    pipeline
        .task(undated_today_off)
        .dates(today_off)
        .schedule(schedules.when_in(RULES, daily_at(time!("03:00")).named("undated_today_off")));
    pipeline.task(today_off_accepts_panics).dates(today_off).accepts(panics_when_asked);
    pipeline.task(market_dated).dates(market_open);
    pipeline.task(closes_the_market).dates(market_open);
    pipeline.task(after_the_market_closes).dates(market_open).after(closes_the_market);
    pipeline.task(never_ready).not_before(ready_in_a_century);
    pipeline.task(ready_when_ended).not_before(ready_after_its_day);
    pipeline
        .task(starts_by_midnight)
        .start_by(by_its_midnight)
        .schedule(schedules.when_in(FIRING, every(10.minutes()).named("starts_by_midnight_today")));
    pipeline.task(starts_by_midnight_quietly).start_by(by_its_midnight).expire_quietly();
    pipeline.task(follows_by_midnight).start_by(by_its_midnight).after(starts_by_midnight);
    pipeline.task(follows_by_own_midnight).start_by(by_its_own_midnight).after(starts_by_midnight);
    pipeline.task(deadline_in_input).start_by(by_the_input).retries(1).retry_after(1.seconds());
    pipeline.task(waits_then_expires).not_before(window_opens).start_by(window_closes);
    pipeline
        .task(finishes_by_input)
        .finish_by(finish_by_the_input)
        .start_by(start_by_the_input)
        .timeout(5.seconds())
        .time_to_stop(1.seconds())
        .retries(1)
        .retry_after(1.seconds());
    pipeline.task(needs_odd_root).needs(odd_root.done_on_same_date());
    pipeline
        .task(dated_clock)
        .dates(all_but_yesterday)
        .schedule(schedules.when_in(FIRING, every(10.minutes()).named("dated_today")))
        .schedule(schedules.when_in(FIRING, every(10.minutes()).named("dated_previous").for_previous_date()));
    pipeline.task(dated_parent);
    pipeline.task(dated_child).dates(odd_days).after(dated_parent);
    pipeline.task(odd_root).dates(odd_days);
    pipeline.task(odd_follower).dates(odd_days).after(odd_root);
    pipeline.task(odd_last).dates(odd_days).after(odd_follower);
    pipeline.task(odd_by_its_own_rule).dates(odd_days_by_another_rule).after(odd_root);
    pipeline.task(odd_needs_dated_target).dates(odd_days).needs(dated_target.done_on_same_date()).after(odd_root);
    pipeline.task(every_date_follower).after(odd_root);
    pipeline.task(dated_when_changed).after(dated_parent.when_changed());
    pipeline.task(undated_parent);
    pipeline.task(dated_after_undated).after(undated_parent);
    pipeline.task(undated_middle).after(dated_parent);
    pipeline.task(dated_after_middle).after(undated_middle);
    pipeline.task(dated_target);
    pipeline.task(needs_same_date).needs(dated_parent.done_on_same_date());
    pipeline.task(latest_only).latest_date_only();
    pipeline.task(dated_program);
    pipeline
        .task(yesterday_at_most)
        .dates(before_today)
        .schedule(schedules.when_in(RULES, daily_at(time!("03:00")).named("yesterday_at_most")));
}
