//! Attributes on a job function stay on the function, docs go on the handle, and `cfg` removes
//! every generated item.

use downbeat::prelude::*;
use downbeat::testing::TestRun;

/// Doubles a number.
#[job]
#[inline]
#[must_use = "a job's result is its output"]
async fn double(_run: Run, value: u32) -> JobResult<u32> {
    Ok(value * 2)
}

/// Replaced by `double`.
#[job]
#[deprecated = "use double"]
async fn old_double(_run: Run, value: u32) -> JobResult<u32> {
    Ok(value * 2)
}

#[tokio::test]
#[expect(deprecated, reason = "the handle carries the deprecation, so naming it warns")]
async fn a_deprecated_job_warns_where_its_handle_is_used() {
    assert_eq!(old_double.test(&TestRun::new(), 2).await, Outcome::Succeeded(4));
}

// `#[cfg]` after `#[job]`, so the macro sees it rather than the compiler removing the function first.
#[job]
#[cfg(any())]
async fn never_compiled(_run: Run) -> JobResult<()> {
    compile_error!("a job behind a false cfg is removed with all its generated items")
}

#[tokio::test]
async fn attributes_stay_on_the_function() {
    let outcome = double.test(&TestRun::new(), 21).await;
    assert_eq!(outcome, Outcome::Succeeded(42));
}

#[test]
fn a_disabled_job_is_not_registered() {
    let names: Vec<_> = downbeat::__private::inventory::iter::<downbeat::__private::CompiledJob>
        .into_iter()
        .map(|registered| registered.name)
        .collect();
    assert!(names.contains(&"double"));
    assert!(!names.contains(&"never_compiled"));
}

/// The environments a job written with a constant exists in.
const NOT_PRODUCTION: &[&str] = &["staging", "dev"];

#[job(environments = ["production"])]
async fn backs_up(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(environments = NOT_PRODUCTION)]
async fn cleans_up(_run: Run) -> JobResult<()> {
    Ok(())
}

#[expect(deprecated, reason = "naming the deprecated job in its pipeline warns")]
fn every_job(pipeline: &mut Pipeline) {
    pipeline.job(double);
    pipeline.job(old_double);
    pipeline.job(backs_up).schedule(daily_at(["02:00"]));
    pipeline.job(cleans_up);
}

/// The snapshot of a definition that names every job here, as `check` requires.
fn snapshot_of_every_job() -> String {
    let mut definition = Definition::new("UTC");
    definition.environments(["production", "staging", "dev"]);
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Calendar) });
    definition.pipeline("all", every_job);
    definition.pipeline("deadlines", deadline_jobs);
    downbeat::testing::snapshot(definition).unwrap()
}

#[test]
fn the_snapshot_names_the_environments_a_job_exists_in() {
    let snapshot = snapshot_of_every_job();
    assert!(
        snapshot.contains("  backs_up\n    schedule: UTC daily at 02:00, in production\n    in production\n"),
        "{snapshot}"
    );
    assert!(
        snapshot.contains("  cleans_up\n    started only by people and programs\n    in staging, dev\n"),
        "{snapshot}"
    );
}

/// The calendar the deadline rules read.
struct Calendar;

/// A date's runs start by its noon, UTC.
fn by_noon(date: NaiveDate, _calendar: &Calendar) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(12, 0, 0).map(|noon| noon.and_utc())
}

/// A market's runs start by its noon, and a closed market's at any time.
fn by_market_noon(date: NaiveDate, market: &String, calendar: &Calendar) -> Option<chrono::DateTime<chrono::Utc>> {
    if market == "closed" { None } else { by_noon(date, calendar) }
}

/// A date is ready from its first hour, UTC.
fn from_one(date: NaiveDate, _calendar: &Calendar) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(1, 0, 0).map(|one| one.and_utc())
}

#[job(not_after = by_noon)]
async fn dated_by_noon(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

#[job(not_before = from_one, not_after = by_market_noon)]
async fn market_by_noon(_run: Run, market: String) -> JobResult<String> {
    Ok(market)
}

#[job(not_after = by_noon)]
async fn undated_by_noon(_run: Run) -> JobResult<()> {
    Ok(())
}

fn deadline_jobs(pipeline: &mut Pipeline) {
    pipeline.job(dated_by_noon);
    pipeline.job(market_by_noon);
    pipeline.job(undated_by_noon);
}

#[test]
fn the_snapshot_names_a_job_s_latest_start_rule_in_either_shape() {
    let snapshot = snapshot_of_every_job();
    assert!(
        snapshot.contains(
            "  dated_by_noon\n    started only by people and programs\n    for every date, latest start by by_noon\n"
        ),
        "{snapshot}"
    );
    assert!(
        snapshot.contains("  market_by_noon\n    started only by people and programs\n    each date ready by from_one, latest start by by_market_noon\n"),
        "{snapshot}"
    );
    assert!(
        snapshot.contains(
            "  undated_by_noon\n    started only by people and programs\n    each date, latest start by by_noon\n"
        ),
        "{snapshot}"
    );
}
