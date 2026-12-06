//! Jobs for tests of dated jobs: the date a run is for, how children and `run.start` inherit it,
//! which dates a job has (undated jobs too), when a date is ready, and the rules that read it. The
//! schedules here run only in `firing`, which tests use one engine step at a time, `rules`, where
//! they never fire, and `check_only`, which no test starts.

use downbeat::prelude::*;

use crate::Text;
use crate::scheduling_jobs::DayRules;

/// The environment of schedules that only `check` sees: no test starts it, so they never fire.
pub const CHECK_ONLY: &str = "check_only";

/// A date is valid on odd days of the month only.
pub fn odd_days(date: NaiveDate, _rules: &DayRules) -> DateIs {
    if chrono::Datelike::day(&date).is_multiple_of(2) { DateIs::Off("even days are off".into()) } else { DateIs::Open }
}

fn always_normal(_date: NaiveDate, _rules: &DayRules) -> Day {
    Day::Normal
}

/// Every date but yesterday is valid: today always is, and the date before today is not, so a
/// schedule for the date before must pass over one.
fn all_but_yesterday(date: NaiveDate, _rules: &DayRules) -> DateIs {
    let yesterday = chrono::Utc::now().date_naive().pred_opt().unwrap_or(date);
    if date == yesterday { DateIs::Off("yesterday is off".into()) } else { DateIs::Open }
}

/// Started by two schedules: one for its occurrence's date, one for the valid date before it.
#[job(dates = all_but_yesterday)]
pub async fn dated_clock(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// The root of a dated chain, started by hand; says which date it ran for.
#[job]
pub async fn dated_parent(_run: Run, date: ForDate, input: Text) -> JobResult<Text> {
    Ok(Text { text: format!("{} on {date}", input.text) })
}

/// Follows `dated_parent`; only odd dates are valid for it.
#[job(dates = odd_days)]
pub async fn dated_child(_run: Run, date: ForDate, input: Text) -> JobResult<Text> {
    Ok(Text { text: format!("{} then {date}", input.text) })
}

/// Follows `dated_parent`, skipped when its input is the one it last succeeded on for the date.
#[job(if_changed)]
pub async fn dated_if_changed(_run: Run, date: ForDate, input: Text) -> JobResult<Text> {
    let _ = date;
    Ok(input)
}

/// Undated; its dated child takes the default date.
#[job]
pub async fn undated_parent(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Follows `undated_parent`.
#[job]
pub async fn dated_after_undated(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Undated, between two dated jobs: follows `dated_parent`.
#[job]
pub async fn undated_middle(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// Follows `undated_middle`, so its date comes from the chain, not its parent.
#[job]
pub async fn dated_after_middle(_run: Run, date: ForDate, input: Text) -> JobResult<Text> {
    Ok(Text { text: format!("{} at last on {date}", input.text) })
}

/// Dated, no input: what `dated_starter` starts.
#[job]
pub async fn dated_target(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Starts `dated_target` for its own date and for the day before, and `echo`, which is undated;
/// returns the three run ids, comma-separated.
#[job]
pub async fn dated_starter(run: Run, date: ForDate) -> JobResult<Text> {
    let same = run.start(dated_target, ()).await?;
    let before = date.pred_opt().unwrap_or(*date);
    let earlier = run.start(dated_target, ()).for_date(before).await?;
    let undated = run.start(crate::echo, Text { text: "undated".into() }).await?;
    Ok(Text { text: format!("{},{},{}", same.run_id(), earlier.run_id(), undated.run_id()) })
}

/// Needs `dated_parent` to have succeeded for the same date.
#[job]
pub async fn needs_same_date(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Runs only for the latest date.
#[job(latest_date_only)]
pub async fn latest_only(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// A dated program job: its function and its program both see the date.
#[program]
pub fn dated_program(date: ForDate) -> Program<Text> {
    crate::shell("printf '{\"text\":\"%s %s\"}' \"$JOB_DATE\" \"$FROM_FUNCTION\" > \"$JOB_OUTPUT_FILE\"")
        .env("FROM_FUNCTION", date)
}

/// Dated, with schedules whose day rule or weekdays turn dates off but no `dates` rule of its own:
/// `check` warns about each.
#[job]
pub async fn dated_by_its_schedule_only(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Every date before today is valid, so today never is.
fn before_today(date: NaiveDate, _rules: &DayRules) -> DateIs {
    if date < chrono::Utc::now().date_naive() { DateIs::Open } else { DateIs::Off("not before today".into()) }
}

/// Dated, with no date of today: running its schedule now is for its latest date, yesterday.
#[job(dates = before_today)]
pub async fn yesterday_at_most(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// The root of a chain whose followers name no `dates` rule: only odd dates are its.
#[job(dates = odd_days)]
pub async fn odd_root(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `odd_root` with no `dates` rule, so it has the root's odd dates.
#[job]
pub async fn odd_follower(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `odd_follower`, with no `dates` rule either: it too has the root's odd dates.
#[job]
pub async fn odd_last(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Today is off: the date an undated run started now is for.
fn today_off(date: NaiveDate, _rules: &DayRules) -> DateIs {
    if date == chrono::Utc::now().date_naive() { DateIs::Off("today is off".into()) } else { DateIs::Open }
}

/// Undated, with dates that leave out today.
#[job(dates = today_off)]
pub async fn undated_today_off(_run: Run) -> JobResult<()> {
    Ok(())
}

/// A market's dates, by its input: the market named `closed` has none.
fn market_open(_date: NaiveDate, market: &Text, _rules: &DayRules) -> DateIs {
    if market.text == "closed" { DateIs::Off("the market is closed".into()) } else { DateIs::Open }
}

/// Dated, for one market, with the market's own dates.
#[job(dates = market_open)]
pub async fn market_dated(_run: Run, date: ForDate, market: Text) -> JobResult<Text> {
    Ok(Text { text: format!("{} on {date}", market.text) })
}

/// A date is ready a century after it, so no run waits it out.
fn ready_in_a_century(date: NaiveDate, _rules: &DayRules) -> Option<chrono::DateTime<chrono::Utc>> {
    date.checked_add_days(chrono::Days::new(36_500)).map(|ready| ready.and_time(chrono::NaiveTime::MIN).and_utc())
}

/// Dated, with dates that are never ready.
#[job(not_before = ready_in_a_century)]
pub async fn never_ready(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// A date is ready when it has ended: today is not, yesterday is.
fn ready_after_its_day(date: NaiveDate, _rules: &DayRules) -> Option<chrono::DateTime<chrono::Utc>> {
    date.succ_opt().map(|next| next.and_time(chrono::NaiveTime::MIN).and_utc())
}

/// Dated, each date ready once it has ended.
#[job(not_before = ready_after_its_day)]
pub async fn ready_when_ended(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Needs `odd_root` for the same date, whose even dates are off.
#[job]
pub async fn needs_odd_root(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// A date's runs start by its first instant: today's latest start has passed, a later date's has not.
fn by_its_midnight(date: NaiveDate, _rules: &DayRules) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(0, 0, 0).map(|midnight| midnight.and_utc())
}

/// Dated, with runs that may start no later than their date's midnight.
#[job(not_after = by_its_midnight)]
pub async fn starts_by_midnight(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Follows `starts_by_midnight` with the same latest start.
#[job(not_after = by_its_midnight)]
pub async fn follows_by_midnight(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Follows however `starts_by_midnight` ended, with the same latest start.
#[job(not_after = by_its_midnight)]
pub async fn ends_after_by_midnight(_run: Run, date: ForDate, _parent: downbeat::Ended<()>) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// The same latest start as `by_its_midnight`, by another rule.
fn by_its_own_midnight(date: NaiveDate, rules: &DayRules) -> Option<chrono::DateTime<chrono::Utc>> {
    by_its_midnight(date, rules)
}

/// Follows `starts_by_midnight` with a latest start of its own.
#[job(not_after = by_its_own_midnight)]
pub async fn follows_by_own_midnight(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// The time by which a run of `deadline_in_input` must start, if any.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, JobData)]
pub struct Deadline {
    pub at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The latest start its input names, whatever the date.
fn by_the_input(_date: NaiveDate, deadline: &Deadline, _rules: &DayRules) -> Option<chrono::DateTime<chrono::Utc>> {
    deadline.at
}

/// Undated; its first call outlasts its latest start and fails, so its second may not start.
#[job(not_after = by_the_input, attempts = 2, backoff = 1.seconds())]
pub async fn deadline_in_input(run: Run, deadline: Deadline) -> JobResult<()> {
    if run.attempt() == 1 {
        let left = deadline.at.map_or_default(|at| (at - chrono::Utc::now()).to_std().unwrap_or_default());
        tokio::time::sleep(left + std::time::Duration::from_millis(200)).await;
        return Err(JobError::msg("fails on purpose after its latest start"));
    }
    Ok(())
}

pub(crate) fn dated_rules_jobs(pipeline: &mut Pipeline) {
    pipeline.job(undated_today_off).schedule(daily_at(["03:00"]).in_environments(["rules"]).named("undated_today_off"));
    pipeline.job(market_dated);
    pipeline.job(never_ready);
    pipeline.job(ready_when_ended);
    pipeline
        .job(starts_by_midnight)
        .schedule(every(10.minutes()).in_environments(["firing"]).named("starts_by_midnight_today"));
    pipeline.job(follows_by_midnight).after(starts_by_midnight);
    pipeline.job(follows_by_own_midnight).after(starts_by_midnight);
    pipeline.job(ends_after_by_midnight).after_ended(starts_by_midnight);
    pipeline.job(deadline_in_input);
    pipeline.job(needs_odd_root).needs(odd_root.done_on_same_date());
    pipeline
        .job(dated_clock)
        .schedule(every(10.minutes()).in_environments(["firing"]).named("dated_today"))
        .schedule(every(10.minutes()).for_previous_date().in_environments(["firing"]).named("dated_previous"));
    pipeline.job(dated_parent);
    pipeline.job(dated_child).after(dated_parent);
    pipeline.job(odd_root);
    pipeline.job(odd_follower).after(odd_root);
    pipeline.job(odd_last).after(odd_follower);
    pipeline.job(dated_if_changed).after(dated_parent);
    pipeline.job(undated_parent);
    pipeline.job(dated_after_undated).after(undated_parent);
    pipeline.job(undated_middle).after(dated_parent);
    pipeline.job(dated_after_middle).after(undated_middle);
    pipeline.job(dated_target);
    pipeline.job(dated_starter);
    pipeline.job(needs_same_date).needs(dated_parent.done_on_same_date());
    pipeline.job(latest_only);
    pipeline.job(dated_program);
    pipeline
        .job(dated_by_its_schedule_only)
        .schedule(daily_at(["03:00"]).day_rule(always_normal).in_environments([CHECK_ONLY]).named("ruled_dates"))
        .schedule(daily_at(["04:00"]).on_weekdays([Weekday::Sat]).in_environments([CHECK_ONLY]).named("weekday_dates"))
        .schedule(
            daily_at(["05:00"])
                .in_environments([CHECK_ONLY])
                .varies_in([CHECK_ONLY], |s| s.shifted(15.minutes()))
                .named("varied_times"),
        );
    pipeline.job(yesterday_at_most).schedule(daily_at(["03:00"]).in_environments(["rules"]).named("yesterday_at_most"));
}
